//! Operations a review reproduced reaching Vulkan undefined behaviour
//! from safe code: each now fails before the driver (or, for an image
//! bound as a texture and a storage image, is bound soundly), the same
//! way on the simulation and on a real device, where the validation
//! layer reports nothing.
#![cfg(all(feature = "ash", feature = "naga"))]

use seam_ash::*;
use seam_core::prelude::*;

fn ash() -> Option<Ash> {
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
    let _ = gpu.clone().perform(Finish);
    let messages = gpu.validation_messages();
    assert!(
        messages.is_empty(),
        "validation reported:\n{}",
        messages.join("\n\n")
    );
}

/// Runs `test` on the simulation, then on a device with validation, where
/// there is one, which must report nothing.
fn both(test: impl Fn(&mut dyn Gpu, GpuFeatures)) {
    let mut sim = SimGpu::new();
    test(&mut sim, GpuFeatures::ALL);
    if let Some(mut gpu) = ash() {
        let features = gpu.inspect(DeviceInfo).features;
        test(&mut gpu, features);
        clean(&gpu);
    }
}

/// A draw's body: the GPU, the program, and its target.
type DrawBody<'a> = dyn Fn(&mut dyn Gpu, Program, Image) -> Result<(), GpuError> + 'a;

/// What these tests need of a GPU, as one object type.
trait Gpu {
    fn draw_program(&mut self, p: DrawPipeline<'_>, bindings: &[BindingKind]) -> Result<(), GpuError>;
    fn draw(
        &mut self,
        p: DrawPipeline<'_>,
        bindings: &[BindingKind],
        draw: &DrawBody<'_>,
    ) -> Result<(), GpuError>;
    fn compute(
        &mut self,
        shader: &Shader,
        bindings: &[BindingKind],
        run: &dyn Fn(&mut dyn Gpu, Program) -> Result<(), GpuError>,
    ) -> Result<(), GpuError>;
    fn image(
        &mut self,
        op: CreateImage,
        then: &mut dyn FnMut(&mut dyn Gpu, Image) -> Result<(), GpuError>,
    ) -> Result<(), GpuError>;
    fn buffer(
        &mut self,
        data: &[u8],
        usage: BufferUsage,
        then: &mut dyn FnMut(&mut dyn Gpu, Buffer) -> Result<(), GpuError>,
    ) -> Result<(), GpuError>;
    fn perform_draw(&mut self, op: Draw<'_>) -> Result<(), GpuError>;
    fn perform_dispatch(&mut self, op: Dispatch<'_>) -> Result<(), GpuError>;
    fn perform_blit(&mut self, op: BlitImage) -> Result<(), GpuError>;
}

impl<G> Gpu for G
where
    G: for<'a> Provide<CreateProgram<'a>>
        + Provide<CreateImage>
        + Provide<CreateBuffer>
        + for<'a> Perform<Upload<'a>>
        + for<'a> Perform<Draw<'a>>
        + for<'a> Perform<Dispatch<'a>>
        + Perform<BlitImage>,
{
    fn draw_program(&mut self, p: DrawPipeline<'_>, bindings: &[BindingKind]) -> Result<(), GpuError> {
        self.acquire(
            CreateProgram::draw("p", ProgramKind::Draw(p), bindings),
            |_, _| Ok(()),
        )
    }

    fn draw(
        &mut self,
        p: DrawPipeline<'_>,
        bindings: &[BindingKind],
        draw: &DrawBody<'_>,
    ) -> Result<(), GpuError> {
        self.acquire(
            CreateProgram::draw("p", ProgramKind::Draw(p), bindings),
            |g, prog| {
                g.acquire(
                    CreateImage::new(8, 8, Format::Rgba8Unorm, ImageUsage::TARGET),
                    |g, img| draw(g, *prog, *img),
                )
            },
        )
    }

    fn compute(
        &mut self,
        shader: &Shader,
        bindings: &[BindingKind],
        run: &dyn Fn(&mut dyn Gpu, Program) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        self.acquire(
            CreateProgram::compute("c", shader.spirv(), "main", bindings),
            |g, prog| run(g, *prog),
        )
    }

    fn image(
        &mut self,
        op: CreateImage,
        then: &mut dyn FnMut(&mut dyn Gpu, Image) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        self.acquire(op, |g, img| then(g, *img))
    }

    fn buffer(
        &mut self,
        data: &[u8],
        usage: BufferUsage,
        then: &mut dyn FnMut(&mut dyn Gpu, Buffer) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        self.acquire(CreateBuffer::new(data.len() as u64, usage), |g, b| {
            g.perform(Upload::new(*b, data))?;
            then(g, *b)
        })
    }

    fn perform_draw(&mut self, op: Draw<'_>) -> Result<(), GpuError> {
        self.perform(op)
    }

    fn perform_dispatch(&mut self, op: Dispatch<'_>) -> Result<(), GpuError> {
        self.perform(op)
    }

    fn perform_blit(&mut self, op: BlitImage) -> Result<(), GpuError> {
        self.perform(op)
    }
}

fn invalid(r: Result<(), GpuError>, says: &str) {
    match r {
        Err(GpuError::Invalid(why)) => assert!(why.contains(says), "{why}"),
        other => panic!("not refused as Invalid ({says}): {other:?}"),
    }
}

fn unsupported(r: Result<(), GpuError>, says: &str) {
    match r {
        Err(GpuError::Unsupported(why)) => assert!(why.contains(says), "{why}"),
        other => panic!("not refused as Unsupported ({says}): {other:?}"),
    }
}

const FLAT: &str = "
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(uv * 2.0 - 1.0, 0.5, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }
";

fn flat(shader: &Shader) -> DrawPipeline<'_> {
    DrawPipeline::new(shader.spirv(), "vs", shader.spirv(), "fs", Format::Rgba8Unorm)
}

fn shader(src: &str) -> Shader {
    Shader::from_wgsl(src).expect("the WGSL compiles and validates")
}

#[test]
fn an_image_sampled_and_stored_in_one_dispatch_is_bound_in_general() {
    let sh = shader(
        "
@group(0) @binding(0) var t: texture_2d<f32>;
@group(0) @binding(1) var s: texture_storage_2d<rgba8unorm, write>;
@compute @workgroup_size(8, 8) fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    textureStore(s, id.xy, textureLoad(t, id.xy, 0) + vec4<f32>(0.1));
}",
    );
    both(|g, _| {
        let kinds = [BindingKind::Texture, BindingKind::StorageImage];
        g.compute(&sh, &kinds, &|g, prog| {
            let usage = ImageUsage::SAMPLED | ImageUsage::STORAGE;
            g.image(CreateImage::new(8, 8, Format::Rgba8Unorm, usage), &mut |g, img| {
                let b = [Bind::Texture(img), Bind::StorageImage(img)];
                g.perform_dispatch(Dispatch::new(prog, &b, [1, 1, 1]))?;
                // And again, from GENERAL.
                g.perform_dispatch(Dispatch::new(prog, &b, [1, 1, 1]))
            })
        })
        .expect("bound soundly");
    });
}

#[test]
fn an_image_sampled_and_stored_in_one_draw_is_bound_in_general() {
    let sh = shader(
        "
@group(0) @binding(0) var t: texture_2d<f32>;
@group(0) @binding(1) var s: texture_storage_2d<rgba8unorm, read>;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(uv * 2.0 - 1.0, 0.5, 1.0);
}
@fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(t, vec2<u32>(p.xy), 0) + textureLoad(s, vec2<u32>(p.xy));
}",
    );
    both(|g, _| {
        let kinds = [BindingKind::Texture, BindingKind::StorageImage];
        g.draw(flat(&sh), &kinds, &|g, prog, target| {
            let usage = ImageUsage::SAMPLED | ImageUsage::STORAGE;
            let mut then = |g: &mut dyn Gpu, img| {
                let b = [Bind::Texture(img), Bind::StorageImage(img)];
                g.perform_draw(Draw::new(prog, target, 3).clear([0.0; 4]).bind(&b))
            };
            g.image(CreateImage::new(8, 8, Format::Rgba8Unorm, usage), &mut then)
        })
        .expect("bound soundly");
    });
}

#[test]
fn viewports_and_scissors_past_the_limits_are_refused() {
    let sh = shader(FLAT);
    both(|g, _| {
        let cases: [(Viewport, &str); 7] = [
            (Viewport::new(0.0, 0.0, 1e9, 8.0), "width"),
            (Viewport::new(0.0, 0.0, f32::NAN, 8.0), "finite"),
            (Viewport::new(0.0, 0.0, f32::INFINITY, 8.0), "finite"),
            (Viewport::new(1e9, 0.0, 8.0, 8.0), "edges"),
            (Viewport::new(0.0, 0.0, 8.0, -1e9), "height"),
            (Viewport::new(-1e6, 0.0, 8.0, 8.0), "edges"),
            (Viewport::new(0.0, 0.0, 8.0, 0.0), "height"),
        ];
        for (v, says) in cases {
            invalid(
                g.draw(flat(&sh), &[], &|g, prog, img| {
                    g.perform_draw(Draw::new(prog, img, 3).clear([0.0; 4]).viewport(v))
                }),
                says,
            );
        }
        for r in [
            Rect::new(i32::MAX - 1, 0, 100, 8),
            Rect::new(0, i32::MAX, 8, 1),
        ] {
            invalid(
                g.draw(flat(&sh), &[], &|g, prog, img| {
                    g.perform_draw(Draw::new(prog, img, 3).clear([0.0; 4]).scissor(r))
                }),
                "far edge",
            );
        }
        // Within them: drawn, flipped too.
        g.draw(flat(&sh), &[], &|g, prog, img| {
            let v = Viewport::new(0.0, 8.0, 8.0, -8.0);
            g.perform_draw(Draw::new(prog, img, 3).clear([0.0; 4]).viewport(v))?;
            let r = Rect::new(4, 4, 4, 4);
            g.perform_draw(Draw::new(prog, img, 3).scissor(r))
        })
        .expect("within the limits");
    });
}

const VIN: &str = "
@vertex fn vs(@location(0) p: vec2<f32>) -> @builtin(position) vec4<f32> { return vec4<f32>(p, 0.0, 1.0); }
@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }
";

#[test]
fn vertex_inputs_past_the_limits_are_refused() {
    let sh = shader(VIN);
    let cases: [(u32, &[VertexAttr], &str); 3] = [
        (
            4096,
            &[VertexAttr::new(0, 0, AttrFormat::F32x2)],
            "Limits::vertex_stride",
        ),
        (
            2048,
            &[VertexAttr::new(0, 2048, AttrFormat::F32)],
            "Limits::vertex_attribute_offset",
        ),
        (
            16,
            &[
                VertexAttr::new(0, 0, AttrFormat::F32x2),
                VertexAttr::new(100, 8, AttrFormat::F32x2),
            ],
            "Limits::vertex_attributes",
        ),
    ];
    let mut sim = SimGpu::new();
    for (stride, attrs, says) in cases {
        invalid(sim.draw_program(flat(&sh).vertices(stride, attrs), &[]), says);
    }
    // An offset past `u32::MAX` once added to its size: refused, no panic.
    invalid(
        sim.draw_program(
            flat(&sh).vertices(16, &[VertexAttr::new(0, u32::MAX - 4, AttrFormat::F32x2)]),
            &[],
        ),
        "vertex_attribute_offset",
    );
    // A device's own limits may be higher: refused past them.
    if let Some(mut gpu) = ash() {
        let l = gpu.inspect(DeviceInfo).limits;
        let past: [(u32, VertexAttr, &str); 3] = [
            (
                l.vertex_stride + 4,
                VertexAttr::new(0, 0, AttrFormat::F32x2),
                "Limits::vertex_stride",
            ),
            (
                l.vertex_stride.min(l.vertex_attribute_offset + 16),
                VertexAttr::new(0, l.vertex_attribute_offset + 4, AttrFormat::F32),
                "Limits::vertex_attribute_offset",
            ),
            (
                16,
                VertexAttr::new(l.vertex_attributes, 0, AttrFormat::F32x2),
                "Limits::vertex_attributes",
            ),
        ];
        for (stride, a, says) in past {
            let attrs = [a];
            let r = gpu.draw_program(flat(&sh).vertices(stride, &attrs), &[]);
            match r {
                Err(GpuError::Invalid(why)) => assert!(
                    why.contains(says) || why.contains("stride"),
                    "{why}"
                ),
                other => panic!("not refused ({says}): {other:?}"),
            }
        }
        clean(&gpu);
    }
}

#[test]
fn target_formats_the_device_does_not_draw_into_are_unsupported() {
    let sh = shader(FLAT);
    let mut sim = SimGpu::new();
    // Not every device tests depth in D24UnormS8Uint (Apple's do not).
    unsupported(
        sim.draw_program(
            flat(&sh).depth(DepthState::new(Format::D24UnormS8Uint)),
            &[],
        ),
        "depth in D24UnormS8Uint",
    );
    // Nor blends 32-bit floats, nor draws into Rgba8Snorm.
    let mut wide = flat(&sh);
    wide.targets[0] = Some(ColorTarget::new(Format::Rgba32Float).blend(Blend::Alpha));
    unsupported(sim.draw_program(wide, &[]), "blend into Rgba32Float");
    let mut snorm = flat(&sh);
    snorm.targets[0] = Some(ColorTarget::new(Format::Rgba8Snorm));
    unsupported(sim.draw_program(snorm, &[]), "draw into Rgba8Snorm");
    // What every device does.
    sim.draw_program(flat(&sh).depth(DepthState::new(Format::D32Float)), &[])
        .expect("D32Float");
    sim.draw_program(flat(&sh).depth(DepthState::new(Format::D16Unorm)), &[])
        .expect("D16Unorm");
    // A device asks its driver: refused there or made, never a
    // validation error.
    if let Some(mut gpu) = ash() {
        for format in [
            Format::D24UnormS8Uint,
            Format::D32FloatS8Uint,
            Format::D16Unorm,
            Format::D32Float,
        ] {
            match gpu.draw_program(flat(&sh).depth(DepthState::new(format)), &[]) {
                Ok(()) | Err(GpuError::Unsupported(_)) => {}
                other => panic!("{format:?}: {other:?}"),
            }
        }
        for format in [Format::Rgba32Float, Format::Rgba8Snorm, Format::Rg11B10Float] {
            let mut p = flat(&sh);
            p.targets[0] = Some(ColorTarget::new(format).blend(Blend::Alpha));
            match gpu.draw_program(p, &[]) {
                Ok(()) | Err(GpuError::Unsupported(_)) => {}
                other => panic!("{format:?}: {other:?}"),
            }
        }
        clean(&gpu);
    }
}

#[test]
fn more_samples_than_the_device_draws_are_refused_when_the_program_is_made() {
    let sh = shader(FLAT);
    both(|g, _| {
        invalid(g.draw_program(flat(&sh).samples(64), &[]), "Limits::samples");
    });
}

#[test]
fn blits_between_signed_and_unsigned_integers_are_refused() {
    both(|g, _| {
        let r = g.image(
            CreateImage::new(8, 8, Format::R32Sint, ImageUsage::SAMPLED),
            &mut |g, a| {
                g.image(
                    CreateImage::new(8, 8, Format::R32Uint, ImageUsage::SAMPLED),
                    &mut |g, b| {
                        g.perform_blit(BlitImage {
                            src: a,
                            src_mip: 0,
                            src_layer: 0,
                            src_rect: [0, 0, 8, 8],
                            dst: b,
                            dst_mip: 0,
                            dst_layer: 0,
                            dst_rect: [0, 0, 8, 8],
                            filter: Filter::Nearest,
                        })
                    },
                )
            },
        );
        invalid(r, "signed and unsigned");
    });
}

#[test]
fn indexed_indirect_draws_need_robust_buffer_access_2() {
    let sh = shader(FLAT);
    both(|g, features| {
        // Three indices, and a command reading a thousand.
        let indices: Vec<u8> = [0u32, 1, 2].iter().flat_map(|i| i.to_le_bytes()).collect();
        let command: Vec<u8> = [1000u32, 1, 0, 0, 0]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        let r = g.draw(flat(&sh), &[], &|g, prog, img| {
            g.buffer(&indices, BufferUsage::INDEX, &mut |g, ib| {
                g.buffer(&command, BufferUsage::INDIRECT, &mut |g, cmd| {
                    g.perform_draw(
                        Draw::new(prog, img, 0)
                            .clear([0.0; 4])
                            .indexed(ib, IndexFormat::U32)
                            .indirect(cmd, 0),
                    )
                })
            })
        });
        if !features.contains(GpuFeatures::DRAW_INDIRECT_FIRST_INSTANCE) {
            unsupported(r, "drawIndirectFirstInstance");
        } else if !features.contains(GpuFeatures::ROBUST_BUFFER_ACCESS_2) {
            unsupported(r, "GpuFeatures::ROBUST_BUFFER_ACCESS_2");
        } else {
            r.expect("defined where robustBufferAccess2 is on");
        }
        // A direct one is checked on the CPU.
        let r = g.draw(flat(&sh), &[], &|g, prog, img| {
            g.buffer(&indices, BufferUsage::INDEX, &mut |g, ib| {
                g.perform_draw(
                    Draw::new(prog, img, 4)
                        .clear([0.0; 4])
                        .indexed(ib, IndexFormat::U32),
                )
            })
        });
        invalid(r, "indices need");
    });
}
