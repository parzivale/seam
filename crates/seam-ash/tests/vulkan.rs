//! `Ash` on a real Vulkan driver (llvmpipe, in CI), with the validation
//! layer and synchronization validation on: a missing barrier or a wrong
//! layout fails the test, not just a wrong pixel. Tests that find no Vulkan
//! device, or no validation layer, say so and pass.
#![cfg(feature = "ash")]

use core::time::Duration;
use seam_ash::*;
use seam_core::future::block_on;
use seam_core::prelude::*;

/// A device with validation, or `None` (and a note) where there is none.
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

/// Fails if the validation layer reported anything.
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

/// WGSL as naga's SPIR-V words, to break (`bad_modules`).
fn raw(src: &str) -> Vec<u32> {
    let module = naga::front::wgsl::parse_str(src).expect("the WGSL parses");
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .expect("the WGSL validates");
    naga::back::spv::write_vec(&module, &info, &naga::back::spv::Options::default(), None)
        .expect("SPIR-V is written")
}

const DOUBLE: &str = "
@group(0) @binding(0) var<storage, read_write> data: array<u32>;
@compute @workgroup_size(1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    data[id.x] = data[id.x] * 2u;
}";

/// The core under test: doubles numbers on the GPU. Generic over the
/// handler, so the same function runs on `Ash` and on `SimGpu`.
fn double<G>(gpu: &mut G, shader: Spirv<'_>, numbers: &[u32]) -> Result<Vec<u32>, GpuError>
where
    G: Provide<CreateBuffer>
        + for<'a> Provide<CreateProgram<'a>>
        + for<'a> Perform<Upload<'a>>
        + for<'a> Perform<Dispatch<'a>>
        + for<'a> Perform<Download<'a>>,
{
    let bytes = u32_bytes(numbers);
    let program = CreateProgram::compute("double", shader, "main", &[BindingKind::StorageBuffer]);
    gpu.acquire(program, |gpu, program| {
        gpu.acquire(
            CreateBuffer::new(bytes.len() as u64, BufferUsage::STORAGE),
            |gpu, buf| {
                gpu.perform(Upload::new(*buf, &bytes))?;
                gpu.perform(Dispatch::new(
                    *program,
                    &[Bind::Storage(*buf)],
                    [numbers.len() as u32, 1, 1],
                ))?;
                let mut out = vec![0; bytes.len()];
                gpu.perform(Download::new(*buf, &mut out))?;
                Ok(bytes_u32(&out))
            },
        )
    })
}

#[test]
fn compute_on_the_gpu_and_in_the_simulation() {
    let Some(mut gpu) = gpu() else { return };
    let shader = wgsl(DOUBLE);
    let numbers: Vec<u32> = (0..1000).collect();
    let real = double(&mut gpu, shader.spirv(), &numbers).unwrap();
    assert_eq!(real, numbers.iter().map(|n| n * 2).collect::<Vec<_>>());
    clean(&gpu);

    let mut sim = SimGpu::new();
    sim.emulate("double", |run| {
        let doubled = u32_bytes(
            &bytes_u32(run.buffer(0))
                .iter()
                .map(|n| n * 2)
                .collect::<Vec<_>>(),
        );
        run.buffer(0).copy_from_slice(&doubled);
    });
    assert_eq!(double(&mut sim, shader.spirv(), &numbers).unwrap(), real);
    assert_eq!(sim.live(), 0, "every scope closed");
}

#[test]
fn the_async_form_awaits_the_same_work() {
    let Some(gpu) = gpu() else { return };
    let shader = wgsl(DOUBLE);
    let out = block_on(async {
        let bytes = u32_bytes(&[5, 6, 7]);
        let program = CreateProgram::compute(
            "double",
            shader.spirv(),
            "main",
            &[BindingKind::StorageBuffer],
        );
        gpu.clone()
            .acquire_async(program, async |gpu, program| {
                gpu.clone()
                    .acquire_async(
                        CreateBuffer::new(12, BufferUsage::STORAGE),
                        async |gpu, buf| {
                            gpu.perform_send(Upload::new(*buf, &bytes)).await?;
                            gpu.perform_send(Dispatch::new(
                                *program,
                                &[Bind::Storage(*buf)],
                                [3, 1, 1],
                            ))
                            .await?;
                            let mut out = vec![0; 12];
                            gpu.perform_send(Download::new(*buf, &mut out)).await?;
                            gpu.perform_send(Finish).await?;
                            Ok::<_, GpuError>(bytes_u32(&out))
                        },
                    )
                    .await
            })
            .await
    })
    .unwrap();
    assert_eq!(out, [10, 12, 14]);
    clean(&gpu);
}

/// Several dependent steps in one batch: write, copy, read back the copy,
/// overwrite the first (a write after a read), and a push constant.
#[test]
fn dependent_steps_get_their_barriers() {
    let Some(mut gpu) = gpu() else { return };
    let add = wgsl(
        "
struct Push { amount: u32 }
var<immediate> push: Push;
@group(0) @binding(0) var<storage, read_write> data: array<u32>;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x < arrayLength(&data) { data[id.x] = data[id.x] + push.amount; }
}",
    );
    let n = 256u32;
    let size = u64::from(n) * 4;
    let program = CreateProgram::compute("add", add.spirv(), "main", &[BindingKind::StorageBuffer])
        .push_constants(4);
    let result = gpu.acquire(program, |gpu, program| {
        gpu.acquire(CreateBuffer::new(size, BufferUsage::STORAGE), |gpu, a| {
            gpu.acquire(CreateBuffer::new(size, BufferUsage::STORAGE), |gpu, b| {
                gpu.perform(Upload::new(*a, &u32_bytes(&vec![1; n as usize])))?;
                gpu.perform(
                    Dispatch::new(*program, &[Bind::Storage(*a)], [n / 64, 1, 1])
                        .push(&10u32.to_le_bytes()),
                )?;
                gpu.perform(CopyBuffer {
                    src: *a,
                    src_offset: 0,
                    dst: *b,
                    dst_offset: 0,
                    size,
                })?;
                // Overwrites `a` after the copy read it.
                gpu.perform(Upload::new(*a, &u32_bytes(&vec![0; n as usize])))?;
                gpu.perform(
                    Dispatch::new(*program, &[Bind::Storage(*b)], [n / 64, 1, 1])
                        .push(&100u32.to_le_bytes()),
                )?;
                let (mut out_a, mut out_b) = (vec![0; size as usize], vec![0; size as usize]);
                gpu.perform(Download::new(*a, &mut out_a))?;
                gpu.perform(Download::new(*b, &mut out_b))?;
                Ok::<_, GpuError>((bytes_u32(&out_a), bytes_u32(&out_b)))
            })
        })
    });
    let (a, b) = result.unwrap();
    assert!(a.iter().all(|&x| x == 0));
    assert!(b.iter().all(|&x| x == 111));
    clean(&gpu);
}

const TRIANGLE: &str = "
struct Out { @builtin(position) pos: vec4<f32>, @location(0) color: vec4<f32> }
@vertex
fn vs(@location(0) pos: vec2<f32>, @location(1) color: vec4<f32>) -> Out {
    return Out(vec4<f32>(pos, 0.0, 1.0), color);
}
@fragment
fn fs(in: Out) -> @location(0) vec4<f32> { return in.color; }";

#[test]
fn drawing_into_an_image() {
    let Some(mut gpu) = gpu() else { return };
    let spirv = wgsl(TRIANGLE);
    let kind = ProgramKind::Draw(
        DrawPipeline::new(spirv.spirv(), "vs", spirv.spirv(), "fs", Format::Rgba8Unorm).vertices(
            24,
            &[
                VertexAttr {
                    location: 0,
                    offset: 0,
                    format: AttrFormat::F32x2,
                },
                VertexAttr {
                    location: 1,
                    offset: 8,
                    format: AttrFormat::F32x4,
                },
            ],
        ),
    );
    // A triangle covering the left half: x from -1 to 0.
    #[rustfmt::skip]
    let vertices = f32_bytes(&[
        -1.0, -1.0,  1.0, 0.0, 0.0, 1.0,
         0.0, -1.0,  1.0, 0.0, 0.0, 1.0,
        -1.0,  3.0,  1.0, 0.0, 0.0, 1.0,
         0.0, -1.0,  1.0, 0.0, 0.0, 1.0,
         0.0,  3.0,  1.0, 0.0, 0.0, 1.0,
        -1.0,  3.0,  1.0, 0.0, 0.0, 1.0,
    ]);
    let (w, h) = (8u32, 4u32);
    let pixels = gpu
        .acquire(
            CreateProgram::draw("triangle", kind, &[]),
            |gpu, program| {
                gpu.acquire(
                    CreateBuffer::new(vertices.len() as u64, BufferUsage::VERTEX),
                    |gpu, vbuf| {
                        gpu.acquire(
                            CreateImage::new(w, h, Format::Rgba8Unorm, ImageUsage::TARGET),
                            |gpu, target| {
                                gpu.perform(Upload::new(*vbuf, &vertices))?;
                                gpu.perform(
                                    Draw::new(*program, *target, 6)
                                        .vertices(*vbuf)
                                        .clear([0.0, 0.0, 1.0, 1.0]),
                                )?;
                                let mut out = vec![0; (w * h * 4) as usize];
                                gpu.perform(DownloadImage::new(*target, &mut out))?;
                                Ok::<_, GpuError>(out)
                            },
                        )
                    },
                )
            },
        )
        .unwrap();
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let want = if x < w / 2 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
            assert_eq!(pixels[i..i + 4], want, "pixel ({x}, {y})");
        }
    }
    clean(&gpu);
}

/// A compute program writing a storage image, then a download of it.
#[test]
fn storage_images() {
    let Some(mut gpu) = gpu() else { return };
    let fill = wgsl(
        "
@group(0) @binding(0) var img: texture_storage_2d<rgba8unorm, write>;
@compute @workgroup_size(1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    textureStore(img, vec2<i32>(id.xy), vec4<f32>(f32(id.x) / 255.0, f32(id.y) / 255.0, 0.0, 1.0));
}",
    );
    let pixels = gpu
        .acquire(
            CreateProgram::compute("fill", fill.spirv(), "main", &[BindingKind::StorageImage]),
            |gpu, program| {
                gpu.acquire(
                    CreateImage::new(4, 4, Format::Rgba8Unorm, ImageUsage::STORAGE),
                    |gpu, img| {
                        gpu.perform(Dispatch::new(
                            *program,
                            &[Bind::StorageImage(*img)],
                            [4, 4, 1],
                        ))?;
                        let mut out = vec![0; 64];
                        gpu.perform(DownloadImage::new(*img, &mut out))?;
                        Ok::<_, GpuError>(out)
                    },
                )
            },
        )
        .unwrap();
    assert_eq!(pixels[(2 * 4 + 3) * 4..(2 * 4 + 3) * 4 + 4], [3, 2, 0, 255]);
    clean(&gpu);
}

/// SPIR-V for GLSL, from glslang where it is installed: WGSL cannot say
/// combined image samplers.
fn glsl(stage: &str, src: &str) -> Option<Vec<u32>> {
    // Unique per call: tests compile in parallel.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("seam-ash-glsl-{}-{n}-{stage}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let (input, output) = (dir.join(format!("shader.{stage}")), dir.join("shader.spv"));
    std::fs::write(&input, src).ok()?;
    let status = std::process::Command::new("glslangValidator")
        .args(["-V", "-o"])
        .arg(&output)
        .arg(&input)
        .output()
        .ok()?;
    if !status.status.success() {
        panic!("glslang: {}", String::from_utf8_lossy(&status.stdout));
    }
    let bytes = std::fs::read(&output).ok()?;
    let _ = std::fs::remove_dir_all(&dir);
    Some(bytes_u32(&bytes))
}

/// Uploads a texture, samples it into a target with premultiplied alpha
/// over a clear colour: what a compositor does for each window.
#[test]
fn sampling_an_uploaded_image() {
    let Some(mut gpu) = gpu() else { return };
    let vs = glsl(
        "vert",
        "#version 450
layout(location = 0) out vec2 uv;
void main() {
    uv = vec2((gl_VertexIndex << 1) & 2, gl_VertexIndex & 2);
    gl_Position = vec4(uv * 2.0 - 1.0, 0.0, 1.0);
}",
    );
    let fs = glsl(
        "frag",
        "#version 450
layout(set = 0, binding = 0) uniform sampler2D tex;
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;
void main() { color = texture(tex, uv); }",
    );
    let (Some(vs), Some(fs)) = (vs, fs) else {
        eprintln!("skipping: glslang is not installed");
        return;
    };
    // SAFETY: glslang's SPIR-V for Vulkan, which naga does not read
    // (combined image samplers). It declares one combined image sampler,
    // at set 0, binding 0, as the program does, bound to a flat 2D image;
    // it only samples it, and the fragment stage reads at location 0 the
    // `vec2` the vertex stage writes there.
    #[allow(unsafe_code)]
    let (vs, fs) = unsafe { (Spirv::new_unchecked(&vs), Spirv::new_unchecked(&fs)) };
    let kind = ProgramKind::Draw(
        DrawPipeline::new(vs, "main", fs, "main", Format::Rgba8Unorm)
            .blend(Blend::PremultipliedAlpha),
    );
    // A 2x2 texture, all half-transparent white, premultiplied.
    let texture = [128u8, 128, 128, 128].repeat(4);
    let pixels = gpu
        .acquire(
            CreateProgram::draw("window", kind, &[BindingKind::SampledImage]),
            |gpu, program| {
                gpu.acquire(
                    CreateImage::new(2, 2, Format::Rgba8Unorm, ImageUsage::SAMPLED),
                    |gpu, tex| {
                        gpu.acquire(CreateSampler::new(Filter::Linear), |gpu, smp| {
                            gpu.acquire(
                                CreateImage::new(4, 4, Format::Rgba8Unorm, ImageUsage::TARGET),
                                |gpu, target| {
                                    gpu.perform(UploadImage::new(*tex, &texture))?;
                                    let bindings = [Bind::Sampled(*tex, *smp)];
                                    let draw = Draw::new(*program, *target, 3)
                                        .clear([0.0, 0.0, 0.0, 1.0])
                                        .bind(&bindings);
                                    gpu.perform(draw)?;
                                    let mut out = vec![0; 64];
                                    gpu.perform(DownloadImage::new(*target, &mut out))?;
                                    Ok::<_, GpuError>(out)
                                },
                            )
                        })
                    },
                )
            },
        )
        .unwrap();
    // White at half coverage over black: half grey, fully opaque.
    for px in pixels.chunks(4) {
        assert!((px[0] as i32 - 128).abs() <= 1 && px[3] == 255, "{px:?}");
    }
    clean(&gpu);
}

/// The four texels of the 2x2 texture the vertex-stage tests sample:
/// red, green / blue, white.
const QUAD: [u8; 16] = [
    255, 0, 0, 255, 0, 255, 0, 255, //
    0, 0, 255, 255, 255, 255, 255, 255,
];

/// Draws a full-screen triangle whose colour the vertex stage samples
/// from [`QUAD`] at `uv`, once per sampler in `samplers`; returns each
/// draw's first pixel. `bind` gives the bindings for the texture and a
/// sampler.
fn sample_in_the_vertex_stage<G>(
    gpu: &mut G,
    program: CreateProgram<'_>,
    samplers: &[CreateSampler],
    bind: fn(Image, Sampler) -> Vec<Bind>,
) -> Result<Vec<[u8; 4]>, GpuError>
where
    G: Provide<CreateImage>
        + Provide<CreateSampler>
        + for<'a> Provide<CreateProgram<'a>>
        + for<'a> Perform<UploadImage<'a>>
        + for<'a> Perform<Draw<'a>>
        + for<'a> Perform<DownloadImage<'a>>,
{
    gpu.acquire(program, |gpu, program| {
        let tex = CreateImage::new(2, 2, Format::Rgba8Unorm, ImageUsage::SAMPLED);
        gpu.acquire(tex, |gpu, tex| {
            gpu.perform(UploadImage::new(*tex, &QUAD))?;
            let target = CreateImage::new(2, 2, Format::Rgba8Unorm, ImageUsage::TARGET);
            gpu.acquire(target, |gpu, target| {
                let mut firsts = Vec::new();
                for desc in samplers {
                    gpu.acquire(*desc, |gpu, smp| {
                        let bindings = bind(*tex, *smp);
                        gpu.perform(Draw::new(*program, *target, 3).bind(&bindings))?;
                        let mut out = [0; 16];
                        gpu.perform(DownloadImage::new(*target, &mut out))?;
                        firsts.push([out[0], out[1], out[2], out[3]]);
                        Ok::<_, GpuError>(())
                    })?;
                }
                Ok(firsts)
            })
        })
    })
}

/// Past the right edge, at `u` = 1.25, `v` = 0.25: texel 0, 0 (red) when
/// repeating, 1, 0 (green) when clamped, the border (white) outside.
const SAMPLERS: [CreateSampler; 3] = [
    CreateSampler::new(Filter::Nearest).address(AddressMode::Repeat),
    CreateSampler::new(Filter::Nearest),
    CreateSampler::new(Filter::Nearest)
        .address(AddressMode::ClampToBorder)
        .border(BorderColor::OpaqueWhite),
];
const EXPECTED: [[u8; 4]; 3] = [[255, 0, 0, 255], [0, 255, 0, 255], [255; 4]];

/// A vertex shader samples, through a combined image sampler (GLSL's
/// `sampler2D`), with whichever sampler the draw binds.
#[test]
fn the_vertex_stage_samples_with_the_bound_sampler() {
    let vs = glsl(
        "vert",
        "#version 450
layout(set = 0, binding = 0) uniform sampler2D tex;
layout(location = 0) flat out vec4 color;
void main() {
    vec2 p = vec2((gl_VertexIndex << 1) & 2, gl_VertexIndex & 2);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
    color = textureLod(tex, vec2(1.25, 0.25), 0.0);
}",
    );
    let fs = glsl(
        "frag",
        "#version 450
layout(location = 0) flat in vec4 color;
layout(location = 0) out vec4 out_color;
void main() { out_color = color; }",
    );
    let (Some(vs), Some(fs)) = (vs, fs) else {
        eprintln!("skipping: glslang is not installed");
        return;
    };
    // SAFETY: glslang's SPIR-V for Vulkan, which naga does not read
    // (combined image samplers). The vertex stage declares one combined
    // image sampler, at set 0, binding 0, as the program does, bound to a
    // flat 2D image, and only samples it; the fragment stage reads at
    // location 0 the flat `vec4` the vertex stage writes there.
    #[allow(unsafe_code)]
    let (vs, fs) = unsafe { (Spirv::new_unchecked(&vs), Spirv::new_unchecked(&fs)) };
    let kind = ProgramKind::Draw(DrawPipeline::new(
        vs,
        "main",
        fs,
        "main",
        Format::Rgba8Unorm,
    ));
    let program = CreateProgram::draw("heights", kind, &[BindingKind::SampledImage]);
    let bind = |t, s| vec![Bind::Sampled(t, s)];

    // The simulation samples as the GPU does.
    let mut sim = SimGpu::new();
    sim.emulate("heights", |run| {
        let color = run.sample(0, [1.25, 0.25]);
        let px = color.map(|c| (c * 255.0).round() as u8);
        let (target, _, _) = run.target();
        for chunk in target.chunks_mut(4) {
            chunk.copy_from_slice(&px);
        }
    });
    assert_eq!(
        sample_in_the_vertex_stage(&mut sim, program, &SAMPLERS, bind).unwrap(),
        EXPECTED
    );

    let Some(mut gpu) = gpu() else { return };
    assert_eq!(
        sample_in_the_vertex_stage(&mut gpu, program, &SAMPLERS, bind).unwrap(),
        EXPECTED
    );
    clean(&gpu);
}

/// The same from WGSL, whose textures and samplers are bound apart.
#[test]
fn the_vertex_stage_samples_a_texture_with_a_separate_sampler() {
    let shader = wgsl(
        "@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;
struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) color: vec4<f32>,
}
@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return Out(vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0), textureSampleLevel(tex, smp, vec2<f32>(1.25, 0.25), 0.0));
}
@fragment
fn fs(in: Out) -> @location(0) vec4<f32> { return in.color; }",
    );
    let kind = ProgramKind::Draw(DrawPipeline::new(
        shader.spirv(),
        "vs",
        shader.spirv(),
        "fs",
        Format::Rgba8Unorm,
    ));
    let program = CreateProgram::draw(
        "heights",
        kind,
        &[BindingKind::Texture, BindingKind::Sampler],
    );
    let bind = |t, s| vec![Bind::Texture(t), Bind::Sampler(s)];

    let mut sim = SimGpu::new();
    sim.emulate("heights", |run| {
        let color = run.sample_with(0, 1, [1.25, 0.25]);
        let px = color.map(|c| (c * 255.0).round() as u8);
        let (target, _, _) = run.target();
        for chunk in target.chunks_mut(4) {
            chunk.copy_from_slice(&px);
        }
    });
    assert_eq!(
        sample_in_the_vertex_stage(&mut sim, program, &SAMPLERS, bind).unwrap(),
        EXPECTED
    );

    let Some(mut gpu) = gpu() else { return };
    assert_eq!(
        sample_in_the_vertex_stage(&mut gpu, program, &SAMPLERS, bind).unwrap(),
        EXPECTED
    );
    clean(&gpu);
}

/// Closing a scope while its resource is still in use defers the
/// destruction; validation would report destroying it in use.
#[test]
fn destroying_in_flight_resources_waits_for_them() {
    let Some(mut gpu) = gpu() else { return };
    let shader = wgsl(DOUBLE);
    let program = CreateProgram::compute(
        "double",
        shader.spirv(),
        "main",
        &[BindingKind::StorageBuffer],
    );
    gpu.acquire(program, |gpu, program| {
        for _ in 0..20 {
            gpu.acquire(CreateBuffer::new(4096, BufferUsage::STORAGE), |gpu, buf| {
                gpu.perform(Upload::new(*buf, &[1; 4096]))?;
                gpu.perform(Dispatch::new(
                    *program,
                    &[Bind::Storage(*buf)],
                    [1024, 1, 1],
                ))?;
                // Submitted, not waited for, then the scope closes.
                gpu.perform(Finish)
            })?;
        }
        gpu.perform(Finish)
    })
    .unwrap();
    clean(&gpu);
}

#[test]
fn mistakes_fail_the_same_way_on_both() {
    let Some(mut gpu) = gpu() else { return };
    fn misuse<G>(gpu: &mut G) -> GpuError
    where
        G: Provide<CreateBuffer> + for<'a> Perform<Upload<'a>>,
    {
        gpu.acquire(CreateBuffer::new(16, BufferUsage::STORAGE), |gpu, buf| {
            gpu.perform(Upload::new(*buf, &[0; 32]))
        })
        .unwrap_err()
    }
    let real = misuse(&mut gpu);
    assert_eq!(real, misuse(&mut SimGpu::new()));
    assert!(matches!(real, GpuError::Invalid(_)), "{real}");
    let info = gpu.inspect(DeviceInfo);
    assert!(info.api_version >= (1, 3, 0));
    clean(&gpu);
}

/// Work submitted without waiting: the submission says whether it is
/// done, and closing its scope waits.
#[test]
fn submitting_without_waiting() {
    let Some(mut gpu) = gpu() else { return };
    let shader = wgsl(DOUBLE);
    let program = CreateProgram::compute(
        "double",
        shader.spirv(),
        "main",
        &[BindingKind::StorageBuffer],
    );
    let out = gpu
        .acquire(program, |gpu, program| {
            gpu.acquire(CreateBuffer::new(16, BufferUsage::STORAGE), |gpu, buf| {
                gpu.perform(Upload::new(*buf, &u32_bytes(&[1, 2, 3, 4])))?;
                gpu.perform(Dispatch::new(*program, &[Bind::Storage(*buf)], [4, 1, 1]))?;
                // Asking does not wait: keep asking until it is done.
                gpu.acquire(Submit::<Submission>::new(), |_, submission| {
                    while !submission.inspect(IsDone)? {
                        std::hint::spin_loop();
                    }
                    Ok::<_, GpuError>(())
                })?;
                // A second submission's scope closes before it is done, and
                // waits.
                gpu.perform(Dispatch::new(*program, &[Bind::Storage(*buf)], [4, 1, 1]))?;
                gpu.acquire(Submit::<Submission>::new(), |_, _| Ok::<_, GpuError>(()))?;
                // Nothing performed since: it lends a finished one.
                gpu.acquire(Submit::<Submission>::new(), |_, submission| {
                    assert!(submission.inspect(IsDone)?);
                    Ok::<_, GpuError>(())
                })?;
                let mut out = [0; 16];
                gpu.perform(Download::new(*buf, &mut out))?;
                Ok::<_, GpuError>(bytes_u32(&out))
            })
        })
        .unwrap();
    assert_eq!(out, [4, 8, 12, 16]);
    assert_eq!(gpu.pending_counts(), (0, 0));
    clean(&gpu);
}

/// Spinning is a setting: none, the default, or a long one all give the
/// same results, sync and async.
#[test]
fn any_spin_gives_the_same_results() {
    let shader = wgsl(DOUBLE);
    for spin in [
        Duration::ZERO,
        AshOptions::default().spin,
        Duration::from_millis(5),
    ] {
        let Ok(mut gpu) = Ash::with(&AshOptions {
            validation: true,
            spin,
            ..AshOptions::default()
        }) else {
            return;
        };
        assert_eq!(double(&mut gpu, shader.spirv(), &[1, 2]).unwrap(), [2, 4]);
        let out = block_on(async {
            let mut gpu = gpu.clone();
            gpu.acquire_async(
                CreateBuffer::new(4, BufferUsage::STORAGE),
                async |gpu, buf| {
                    gpu.perform_async(Upload::new(*buf, &[3; 4])).await?;
                    let mut out = [0; 4];
                    gpu.perform_async(Download::new(*buf, &mut out)).await?;
                    Ok::<_, GpuError>(out)
                },
            )
            .await
        })
        .unwrap();
        assert_eq!(out, [3; 4]);
        clean(&gpu);
    }
}

/// Many tasks on a multithreaded runtime share one device; each gets its
/// own numbers back.
#[test]
fn tasks_on_tokio_share_one_device() {
    let Some(gpu) = gpu() else { return };
    let shader = std::sync::Arc::new(wgsl(DOUBLE));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .build()
        .unwrap();
    runtime.block_on(async {
        let tasks: Vec<_> = (0..16u32)
            .map(|i| {
                let mut gpu = gpu.clone();
                let shader = shader.clone();
                tokio::spawn(async move {
                    let program = CreateProgram::compute(
                        "double",
                        shader.spirv(),
                        "main",
                        &[BindingKind::StorageBuffer],
                    );
                    gpu.acquire_send(program, async |gpu, program| {
                        gpu.acquire_send(
                            CreateBuffer::new(8, BufferUsage::STORAGE),
                            async |gpu, buf| {
                                let mut out = vec![0; 8];
                                for _ in 0..4 {
                                    gpu.perform_send(Upload::new(*buf, &u32_bytes(&[i, i + 1])))
                                        .await?;
                                    gpu.perform_send(Dispatch::new(
                                        *program,
                                        &[Bind::Storage(*buf)],
                                        [2, 1, 1],
                                    ))
                                    .await?;
                                    gpu.perform_send(Download::new(*buf, &mut out)).await?;
                                }
                                Ok::<_, GpuError>((i, bytes_u32(&out)))
                            },
                        )
                        .await
                    })
                    .await
                })
            })
            .collect();
        for task in tasks {
            let (i, out) = task.await.unwrap().unwrap();
            assert_eq!(out, [2 * i, 2 * (i + 1)]);
        }
    });
    let mut gpu = gpu;
    gpu.perform(Finish).unwrap();
    assert_eq!(gpu.pending_counts(), (0, 0));
    clean(&gpu);
}

/// A download dropped before the GPU finishes leaves its staging memory to
/// be freed once the batch is done, not in use and not leaked.
#[test]
fn cancelled_downloads_free_their_staging() {
    let Ok(gpu) = Ash::with(&AshOptions {
        validation: true,
        spin: Duration::ZERO,
        ..AshOptions::default()
    }) else {
        return;
    };
    let shader = wgsl(DOUBLE);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let cancelled = runtime.block_on(async {
        let mut gpu = gpu.clone();
        let program = CreateProgram::compute(
            "double",
            shader.spirv(),
            "main",
            &[BindingKind::StorageBuffer],
        );
        gpu.acquire_send(program, async |gpu, program| {
            gpu.acquire_send(
                CreateBuffer::new(1 << 20, BufferUsage::STORAGE),
                async |gpu, buf| {
                    let mut cancelled = 0;
                    for _ in 0..8 {
                        gpu.perform_send(Dispatch::new(
                            *program,
                            &[Bind::Storage(*buf)],
                            [65535, 1, 1],
                        ))
                        .await?;
                        let mut out = vec![0; 1 << 20];
                        let download = gpu.perform_send(Download::new(*buf, &mut out));
                        tokio::select! {
                            biased;
                            done = download => done?,
                            () = std::future::ready(()) => cancelled += 1,
                        }
                    }
                    gpu.perform_send(Finish).await?;
                    Ok::<_, GpuError>(cancelled)
                },
            )
            .await
        })
        .await
        .unwrap()
    });
    // At least one was dropped mid-flight on llvmpipe; either way nothing
    // is left once everything finished.
    eprintln!("{cancelled} of 8 downloads cancelled");
    assert_eq!(gpu.pending_counts(), (0, 0));
    clean(&gpu);
}

/// Programs compile off the calling thread in the async form; a creation
/// dropped part way leaves nothing behind.
#[test]
fn async_program_creation_and_abandoning_it() {
    let Some(gpu) = gpu() else { return };
    let shader = wgsl(DOUBLE);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        for _ in 0..4 {
            let mut gpu = gpu.clone();
            let program = CreateProgram::compute(
                "double",
                shader.spirv(),
                "main",
                &[BindingKind::StorageBuffer],
            );
            let create = gpu.acquire_send(program, async |_, _| Ok::<_, GpuError>(()));
            tokio::select! {
                biased;
                done = create => done.unwrap(),
                () = std::future::ready(()) => {}
            }
        }
    });
    // Abandoned programs are destroyed once their compiles finish; give
    // them the time.
    std::thread::sleep(Duration::from_millis(500));
    let mut gpu = gpu;
    assert_eq!(double(&mut gpu, shader.spirv(), &[21]).unwrap(), [42]);
    clean(&gpu);
}

const NOTHING: &str = "
@compute @workgroup_size(64) fn main() {}
@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0, 0.0, 0.0, 1.0); }
@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }
";

/// Why each of a series of programs whose code is not SPIR-V, or lacks
/// the entry point it names, is refused: before Vulkan sees it, since
/// handing Vulkan such a module is undefined behaviour.
fn bad_modules<G>(gpu: &mut G) -> Vec<String>
where
    G: for<'a> Provide<CreateProgram<'a>>,
{
    let good = raw(NOTHING);
    let mut swapped = good.clone();
    swapped[0] = swapped[0].swap_bytes();
    let mut version_2 = good.clone();
    version_2[1] = 0x0002_0000;
    // The compute entry point renamed "\xffain": not UTF-8.
    let mut odd_name = good.clone();
    let at = odd_name
        .iter()
        .position(|&w| w == u32::from_le_bytes(*b"main"))
        .expect("the name `main`");
    odd_name[at] = u32::from_le_bytes([0xff, b'a', b'i', b'n']);
    let garbage = [0xdead_beef_u32; 8];
    let computes: [(&[u32], &str); 9] = [
        (&[], "main"),
        (&garbage, "main"),
        (&swapped, "main"),
        (&version_2, "main"),
        // The header, cut short.
        (&good[..3], "main"),
        // The first instruction (an `OpCapability`, two words), cut short.
        (&good[..6], "main"),
        (&good, "nope"),
        (&good, "main\0"),
        (&odd_name, "main"),
    ];
    // SAFETY: each of these is refused by seam's checks, so none reaches
    // a driver (and what `Spirv::new_unchecked` promises is of the
    // modules that pass them).
    #[allow(unsafe_code)]
    let computes = computes.map(|(code, entry)| (unsafe { Spirv::new_unchecked(code) }, entry));
    let mut programs: Vec<CreateProgram<'_>> = computes
        .iter()
        .map(|&(code, entry)| CreateProgram::compute("bad", code, entry, &[]))
        .collect();
    // An entry point of the wrong execution model.
    // SAFETY: as above.
    #[allow(unsafe_code)]
    let good = unsafe { Spirv::new_unchecked(&good) };
    programs.push(CreateProgram::compute("bad", good, "vs", &[]));
    let draw = DrawPipeline::new(good, "fs", good, "fs", Format::Rgba8Unorm);
    programs.push(CreateProgram::draw("bad", ProgramKind::Draw(draw), &[]));
    // The same mistakes in naga-checked code.
    let checked = wgsl(NOTHING);
    programs.push(CreateProgram::compute("bad", checked.spirv(), "nope", &[]));
    programs.push(CreateProgram::compute("bad", checked.spirv(), "vs", &[]));
    programs
        .into_iter()
        .map(|op| match gpu.acquire(op, |_, _| Ok::<_, GpuError>(())) {
            Err(GpuError::Invalid(why)) => why,
            other => panic!("not refused as invalid: {other:?}"),
        })
        .collect()
}

#[test]
fn modules_that_are_not_spirv_or_lack_their_entry_are_refused() {
    let sim = bad_modules(&mut SimGpu::new());
    let want = [
        "there is no SPIR-V",
        "is not SPIR-V (it starts 0xdeadbeef",
        "in the other byte order",
        "is not 1.0 to 1.6",
        "ends inside its header",
        "truncated or malformed (an instruction at word 5 claims 2 words, and 1 remain)",
        "no GLCompute entry point \"nope\"",
        "entry point \"main\\0\" holds a NUL byte",
        "no GLCompute entry point \"main\" (it has: \"\\xffain\" (GLCompute), \"vs\" (Vertex), \"fs\" (Fragment))",
        "no GLCompute entry point \"vs\" (it has: \"main\" (GLCompute), \"vs\" (Vertex), \"fs\" (Fragment))",
        "no Vertex entry point \"fs\"",
        "no GLCompute entry point \"nope\" (it has: \"main\" (Compute), \"vs\" (Vertex), \"fs\" (Fragment))",
        "no GLCompute entry point \"vs\"",
    ];
    assert_eq!(sim.len(), want.len(), "{sim:#?}");
    for (got, want) in sim.iter().zip(want) {
        assert!(got.contains(want), "{got:?} does not say {want:?}");
    }
    let Some(mut gpu) = gpu() else { return };
    assert_eq!(bad_modules(&mut gpu), sim);
    clean(&gpu);
}

/// Why a dispatch of one more workgroup than the device takes, on each
/// axis, is refused.
fn too_many_groups<G>(gpu: &mut G) -> Vec<String>
where
    G: for<'a> Provide<CreateProgram<'a>> + for<'a> Perform<Dispatch<'a>> + Inspect<DeviceInfo>,
{
    let max = gpu.inspect(DeviceInfo).limits.workgroups;
    let code = wgsl(NOTHING);
    let program = CreateProgram::compute("nothing", code.spirv(), "main", &[]);
    gpu.acquire(program, |gpu, p| {
        let mut errors = Vec::new();
        for axis in 0..3 {
            let Some(over) = max[axis].checked_add(1) else {
                continue;
            };
            let mut groups = [1; 3];
            groups[axis] = over;
            match gpu.perform(Dispatch::new(*p, &[], groups)) {
                Err(GpuError::Invalid(why)) => errors.push(why),
                other => panic!("{groups:?} not refused: {other:?}"),
            }
        }
        Ok::<_, GpuError>(errors)
    })
    .unwrap()
}

#[test]
fn dispatches_past_the_workgroup_limit_are_refused() {
    let sim = too_many_groups(&mut SimGpu::new());
    assert_eq!(sim.len(), 3);
    assert!(
        sim[0].contains("[65536, 1, 1] workgroups is more than the device dispatches"),
        "{sim:?}"
    );
    let Some(mut gpu) = gpu() else { return };
    let real = too_many_groups(&mut gpu);
    assert!(
        real.iter()
            .all(|why| why.contains("more than the device dispatches")),
        "{real:?}"
    );
    clean(&gpu);
}
