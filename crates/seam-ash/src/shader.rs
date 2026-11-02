//! Shader code: what a program is made from. [`Spirv`] is the code a
//! program takes; [`Shader`] (feature `naga`) is code naga has checked,
//! the safe way to make one.

#[cfg(feature = "naga")]
use std::format;
#[cfg(feature = "naga")]
use std::string::{String, ToString};
#[cfg(feature = "naga")]
use std::vec::Vec;

/// Shader code for a program ([`ProgramKind::Compute`](crate::ProgramKind),
/// [`DrawPipeline`](crate::DrawPipeline)): SPIR-V, either checked by naga
/// ([`Shader::spirv`], feature `naga`) or promised valid by the caller
/// ([`Spirv::new_unchecked`]).
///
/// Both are checked again when a program is made from them, by every
/// handler alike, and fail with [`GpuError::Invalid`](crate::GpuError)
/// (see the crate's [What is checked](crate#what-is-checked)); only code
/// from a [`Shader`] is checked through and through.
#[derive(Debug, Clone, Copy)]
pub struct Spirv<'a>(pub(crate) Code<'a>);

#[derive(Debug, Clone, Copy)]
pub(crate) enum Code<'a> {
    /// The caller's promise, [`Spirv::new_unchecked`].
    Unchecked(&'a [u32]),
    /// naga's.
    #[cfg(feature = "naga")]
    Checked(&'a Shader),
}

impl<'a> Spirv<'a> {
    /// SPIR-V words, from anything that compiles to SPIR-V (rust-gpu,
    /// glslang, DXC, a `.spv` file read with [`bytes_u32`](crate::bytes_u32)),
    /// with only seam's cheap checks: when a program is made from it, its
    /// header, the length of each instruction, its entry point (by name and
    /// execution model), its workgroup size (where it is a literal or a
    /// constant seam evaluates) against [`Limits`](crate::Limits), and that
    /// the specialization constants the program sets are 32-bit or `bool`
    /// ones, what fails being [`GpuError::Invalid`](crate::GpuError); and
    /// that the `VulkanMemoryModel` and `VulkanMemoryModelDeviceScope`
    /// capabilities it declares are features the device has
    /// ([`GpuFeatures`](crate::GpuFeatures)' `MEMORY_MODEL` and
    /// `MEMORY_MODEL_DEVICE_SCOPE`), else
    /// [`GpuError::Unsupported`](crate::GpuError).
    ///
    /// # Safety
    ///
    /// Vulkan does not promise to refuse a module that breaks its rules:
    /// using one is undefined behaviour. So for every program made from
    /// these words that passes seam's checks above (what they refuse
    /// reaches no driver), on every device it is made on, the caller
    /// promises the following ([`SimGpu`](crate::SimGpu) runs no code, so
    /// a program made on it needs none of it):
    ///
    /// - the module is valid SPIR-V for the Vulkan version its target
    ///   names, at most 1.3 (what `spirv-val --target-env vulkan1.2`
    ///   accepts, for rust-gpu's recipe, `spirv-unknown-vulkan1.2`), and
    ///   needs only capabilities, extensions and features the device has
    ///   and `Ash` enables (`Ash` enables `robustBufferAccess` on every
    ///   device; and image cube arrays, the Vulkan memory model, its
    ///   device scope (`vulkanMemoryModelDeviceScope`), buffer device
    ///   addresses and `robustBufferAccess2` where the device has them,
    ///   which [`GpuFeatures`](crate::GpuFeatures)' `CUBE_ARRAY`,
    ///   `MEMORY_MODEL`, `MEMORY_MODEL_DEVICE_SCOPE`, `ADDRESSES` and
    ///   `ROBUST_BUFFER_ACCESS_2` report; and no other optional feature a
    ///   shader uses: not `fragmentStoresAndAtomics`, not
    ///   `shaderFloat64`). The memory model's capabilities seam checks;
    ///   the rest is the caller's;
    /// - the resources the named entry point uses match the program: each
    ///   is in set 0, at a binding
    ///   [`CreateProgram::bindings`](crate::CreateProgram) declares, of
    ///   that [`BindingKind`](crate::BindingKind) and no longer an array
    ///   than [`CreateProgram::counts`](crate::CreateProgram) says; its
    ///   push constant block fits in
    ///   [`CreateProgram::push_constants`](crate::CreateProgram) bytes; and
    ///   the resources bound when it runs are what it reads them as (image
    ///   dimensions, arrays, sample counts, formats; buffers at least as
    ///   large as the blocks it reads);
    /// - it reads and writes only within its resources (Vulkan does not
    ///   bound a shader's accesses in general: the `robustBufferAccess`
    ///   `Ash` turns on, for vertex buffers, bounds those to bound uniform
    ///   and storage buffers too, but not to images, nor through buffer
    ///   addresses, and seam does not lean on it);
    /// - where its workgroup size is one seam cannot evaluate (a
    ///   `LocalSizeId` or `WorkgroupSize` from a specialization constant
    ///   expression), it is within the device's
    ///   [`Limits::workgroup_size`](crate::Limits) and
    ///   [`Limits::workgroup_invocations`](crate::Limits) (one seam
    ///   evaluates, it checks); and its workgroup memory is within
    ///   [`Limits::workgroup_memory`](crate::Limits);
    /// - specialized with the program's
    ///   [`constants`](crate::CreateProgram), it is still valid;
    /// - in a draw program, the vertex stage's inputs are fed by the
    ///   pipeline's [`VertexAttr`](crate::VertexAttr)s, of the same numeric
    ///   type, and the fragment stage's inputs are outputs of the vertex
    ///   stage, of the same type.
    ///
    /// rust-gpu's output is valid SPIR-V (`spirv-builder` runs `spirv-val`
    /// on what it writes), and declares the Vulkan memory model, which
    /// seam checks the device has (`GpuFeatures::MEMORY_MODEL`); the rest
    /// is the shader's author's to keep. naga cannot read rust-gpu's
    /// modules, so they have no checked path.
    #[allow(unsafe_code)] // A promise: see above.
    pub const unsafe fn new_unchecked(words: &'a [u32]) -> Self {
        Self(Code::Unchecked(words))
    }

    /// No code: a stand-in in a program's owned description, whose code
    /// is put back before the program is made.
    #[cfg(feature = "ash")]
    pub(crate) const fn placeholder() -> Self {
        Self(Code::Unchecked(&[]))
    }
}

#[cfg(feature = "naga")]
impl<'a> From<&'a Shader> for Spirv<'a> {
    fn from(shader: &'a Shader) -> Self {
        shader.spirv()
    }
}

/// Shader code naga has parsed and validated: the safe way to make a
/// program (feature `naga`, on by default).
///
/// [`from_wgsl`](Self::from_wgsl) compiles WGSL, and
/// [`from_spirv`](Self::from_spirv) reads SPIR-V; either is validated by
/// naga with all its checks, for only what every Vulkan 1.3 device runs
/// (no `f64`, `i64` or `f16`, no subgroup operations, no binding arrays,
/// no clip distances, no per-sample shading). A program made from it is
/// checked further, against the program and the device: its resources
/// against the program's bindings and push constants, its workgroup size
/// and memory against [`Limits`](crate::Limits), its vertex inputs
/// against the pipeline's attributes and its fragment outputs against the
/// targets; and what each binding holds when it runs, against what the
/// shader reads it as. Its specialization constants (WGSL's `override`,
/// SPIR-V's `OpSpecConstant`) are set by naga from
/// [`CreateProgram::constants`](crate::CreateProgram), so 32-bit and
/// `bool` ones only. Then naga writes the SPIR-V the driver is given,
/// with bounds checks on every access, so the shader cannot read or
/// write past what is bound. Nothing about it is the caller's promise.
///
/// What it refuses, [`Spirv::new_unchecked`] takes, on the caller's
/// word. rust-gpu's modules are among those: naga does not read them.
///
/// ```
/// use seam_ash::*;
///
/// let shader = Shader::from_wgsl(
///     "@compute @workgroup_size(64) fn main(@builtin(global_invocation_id) id: vec3<u32>) {}",
/// )
/// .unwrap();
/// let program = CreateProgram::compute("nothing", shader.spirv(), "main", &[]);
/// # let _ = program;
/// assert!(Shader::from_wgsl("fn main( {").is_err());
/// ```
#[cfg(feature = "naga")]
#[derive(Clone)]
pub struct Shader {
    module: naga::Module,
}

#[cfg(feature = "naga")]
impl core::fmt::Debug for Shader {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Shader")
            .field(
                "entry_points",
                &self
                    .module
                    .entry_points
                    .iter()
                    .map(|e| (e.name.as_str(), e.stage))
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "naga")]
impl Shader {
    /// Compiles WGSL. An error is [`GpuError::Invalid`](crate::GpuError),
    /// with naga's account of what is wrong and where.
    pub fn from_wgsl(source: &str) -> Result<Self, crate::GpuError> {
        let module = naga::front::wgsl::parse_str(source)
            .map_err(|e| crate::invalid(format!("WGSL: {}", e.emit_to_string(source))))?;
        validator()
            .validate(&module)
            .map_err(|e| crate::invalid(format!("WGSL: {}", e.emit_to_string(source))))?;
        Ok(Self { module })
    }

    /// Reads SPIR-V words (a `.spv` file's bytes as
    /// [`bytes_u32`](crate::bytes_u32) reads them). What the driver is
    /// given is not these words but naga's own writing of what it read,
    /// so naga's understanding of the module is what runs, and nothing
    /// naga's reader overlooks reaches the driver. naga does not read
    /// every module (not rust-gpu's). An error
    /// is [`GpuError::Invalid`](crate::GpuError).
    pub fn from_spirv(words: &[u32]) -> Result<Self, crate::GpuError> {
        crate::validate::module(words, "SPIR-V")?;
        let options = naga::front::spv::Options::default();
        let module = naga::front::spv::Frontend::new(words.iter().copied(), &options)
            .parse()
            .map_err(|e| crate::invalid(format!("SPIR-V: naga cannot read it: {}", chain(&e))))?;
        if module.entry_points.is_empty() {
            // naga leaves out an entry point it cannot follow.
            return Err(crate::invalid(
                "SPIR-V: naga reads no entry point in it".to_string(),
            ));
        }
        validator()
            .validate(&module)
            .map_err(|e| crate::invalid(format!("SPIR-V: invalid: {}", chain(&e))))?;
        Ok(Self { module })
    }

    /// The code, for a program.
    pub const fn spirv(&self) -> Spirv<'_> {
        Spirv(Code::Checked(self))
    }
}

/// An error and its sources, on one line.
#[cfg(feature = "naga")]
fn chain(e: &dyn core::error::Error) -> String {
    let mut out = e.to_string();
    let mut at = e.source();
    while let Some(s) = at {
        out.push_str(": ");
        out.push_str(&s.to_string());
        at = s.source();
    }
    out
}

/// naga's validator, with all its checks, for what every Vulkan 1.3
/// device runs: push constants (naga's immediates), nothing optional.
#[cfg(feature = "naga")]
fn validator() -> naga::valid::Validator {
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::IMMEDIATES,
    )
}

/// What a checked stage gives the rest of the checks: the words to give
/// the driver, its inputs and outputs by location, and the textures it
/// samples with each sampler, by binding.
#[cfg(feature = "naga")]
pub(crate) struct Prepared {
    pub words: Vec<u32>,
    pub sampled: Vec<(u32, u32)>,
    pub inputs: Vec<(u32, naga::TypeInner)>,
    pub outputs: Vec<(u32, naga::TypeInner)>,
}

/// Locations a vertex stage's outputs and a fragment stage's inputs
/// reach: 60 components (Vulkan's least `maxVertexOutputComponents`, less
/// the position's four), four to a location.
#[cfg(feature = "naga")]
const INTERSTAGE_LOCATIONS: u32 = 15;

/// SPIR-V capabilities every Vulkan 1.3 device has, with no feature
/// enabled: Matrix, Shader, InputAttachment, Sampled1D, Image1D,
/// SampledBuffer, ImageBuffer, StorageImageExtendedFormats, ImageQuery,
/// DerivativeControl.
#[cfg(feature = "naga")]
const CAPABILITIES: [u32; 10] = [0, 1, 40, 43, 44, 46, 47, 49, 50, 51];

/// Extensions likewise: storage buffers' storage class (core since
/// Vulkan 1.1).
#[cfg(feature = "naga")]
const EXTENSIONS: [&[u8]; 1] = [b"SPV_KHR_storage_buffer_storage_class"];

#[cfg(feature = "naga")]
fn naga_stage(stage: crate::validate::Stage) -> naga::ShaderStage {
    match stage {
        crate::validate::Stage::Vertex => naga::ShaderStage::Vertex,
        crate::validate::Stage::Fragment => naga::ShaderStage::Fragment,
        crate::validate::Stage::Compute => naga::ShaderStage::Compute,
    }
}

/// A storage image format, as seam's.
#[cfg(feature = "naga")]
fn storage_format(f: naga::StorageFormat) -> Option<crate::Format> {
    use crate::Format as F;
    use naga::StorageFormat as S;
    Some(match f {
        S::R8Unorm => F::R8Unorm,
        S::R8Uint => F::R8Uint,
        S::Rg8Unorm => F::Rg8Unorm,
        S::Rgba8Unorm => F::Rgba8Unorm,
        S::Rgba8Snorm => F::Rgba8Snorm,
        S::Rgba8Uint => F::Rgba8Uint,
        S::R16Unorm => F::R16Unorm,
        S::Rgba16Unorm => F::Rgba16Unorm,
        S::R16Float => F::R16Float,
        S::Rg16Float => F::Rg16Float,
        S::Rgba16Float => F::Rgba16Float,
        S::R16Uint => F::R16Uint,
        S::R32Float => F::R32Float,
        S::Rg32Float => F::Rg32Float,
        S::Rgba32Float => F::Rgba32Float,
        S::R32Uint => F::R32Uint,
        S::Rg32Uint => F::Rg32Uint,
        S::Rgba32Uint => F::Rgba32Uint,
        S::R32Sint => F::R32Sint,
        S::Rgb10a2Unorm => F::Rgb10A2Unorm,
        S::Rg11b10Ufloat => F::Rg11B10Float,
        _ => return None,
    })
}

/// A vertex attribute's numeric type, as naga's scalar kind.
#[cfg(feature = "naga")]
const fn attr_kind(f: crate::AttrFormat) -> naga::ScalarKind {
    use crate::AttrFormat as A;
    match f {
        A::U32 | A::U32x2 | A::U32x3 | A::U32x4 | A::U8x4 => naga::ScalarKind::Uint,
        A::I32 | A::I32x2 | A::I32x3 | A::I32x4 => naga::ScalarKind::Sint,
        _ => naga::ScalarKind::Float,
    }
}

/// A target format's numeric type, as naga's scalar kind.
#[cfg(feature = "naga")]
const fn format_kind(f: crate::Format) -> naga::ScalarKind {
    match f {
        crate::Format::R32Sint => naga::ScalarKind::Sint,
        f if f.is_integer() => naga::ScalarKind::Uint,
        _ => naga::ScalarKind::Float,
    }
}

/// The scalar kind of a scalar or vector type, and its width.
#[cfg(feature = "naga")]
const fn scalar(ty: &naga::TypeInner) -> Option<naga::Scalar> {
    match *ty {
        naga::TypeInner::Scalar(s) | naga::TypeInner::Vector { scalar: s, .. } => Some(s),
        _ => None,
    }
}

/// An entry point's user-defined inputs or outputs: each location and its
/// type, structs' members flattened. `None` for something seam does not
/// follow.
#[cfg(feature = "naga")]
fn locations(
    module: &naga::Module,
    io: impl Iterator<Item = (naga::Handle<naga::Type>, Option<naga::Binding>)>,
) -> Option<Vec<(u32, naga::TypeInner)>> {
    let mut out = Vec::new();
    let mut one = |ty: naga::Handle<naga::Type>, binding: &naga::Binding| match binding {
        naga::Binding::BuiltIn(_) => Some(()),
        naga::Binding::Location {
            location,
            blend_src: None,
            ..
        } => {
            out.push((*location, module.types[ty].inner.clone()));
            Some(())
        }
        naga::Binding::Location { .. } => None,
    };
    for (ty, binding) in io {
        match (&module.types[ty].inner, binding) {
            (_, Some(b)) => one(ty, &b)?,
            (naga::TypeInner::Struct { members, .. }, None) => {
                for m in members {
                    one(m.ty, m.binding.as_ref()?)?;
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

/// Checks the stage of `shader` named `entry` against the program `op`
/// and the device's `limits`, records what each of its bindings needs in
/// `needs` (by slot), and has naga write its SPIR-V, the program's
/// specialization constants set.
#[cfg(feature = "naga")]
pub(crate) fn prepare(
    shader: &Shader,
    op: &crate::CreateProgram<'_>,
    entry: &str,
    stage: crate::validate::Stage,
    limits: &crate::Limits,
    needs: &mut [crate::validate::Need],
) -> Result<Prepared, crate::GpuError> {
    use crate::validate::{Class, Dim, Need};
    use crate::{BindingKind, invalid};
    use naga::{AddressSpace, ImageClass, ImageDimension, ScalarKind, TypeInner};

    let label = op.label;
    let st = naga_stage(stage);
    let fail = |why: String| invalid(format!("program `{label}`: {why}"));
    if !shader
        .module
        .entry_points
        .iter()
        .any(|e| e.stage == st && e.name == entry)
    {
        let found: Vec<String> = shader
            .module
            .entry_points
            .iter()
            .map(|e| format!("{:?} ({:?})", e.name, e.stage))
            .collect();
        return Err(fail(format!(
            "the shader has no {} entry point {entry:?} (it has: {})",
            stage.name(),
            if found.is_empty() {
                "none".into()
            } else {
                found.join(", ")
            }
        )));
    }

    // The one entry point, and only what it uses.
    let mut module = shader.module.clone();
    module
        .entry_points
        .retain(|e| e.stage == st && e.name == entry);
    naga::compact::compact(&mut module, naga::compact::KeepUnused::No);
    let info = validator()
        .validate(&module)
        .map_err(|e| fail(format!("invalid: {}", chain(&e))))?;

    // Its specialization constants, from the program's.
    let mut constants = naga::back::PipelineConstants::default();
    for c in op.constants {
        let Some((_, o)) = module
            .overrides
            .iter()
            .find(|(_, o)| o.id.map(u32::from) == Some(c.id))
        else {
            continue;
        };
        let value = match module.types[o.ty].inner {
            TypeInner::Scalar(naga::Scalar {
                kind: ScalarKind::Uint,
                width: 4,
            }) => f64::from(c.bits),
            TypeInner::Scalar(naga::Scalar {
                kind: ScalarKind::Sint,
                width: 4,
            }) => f64::from(c.bits as i32),
            TypeInner::Scalar(naga::Scalar {
                kind: ScalarKind::Float,
                width: 4,
            }) => f64::from(f32::from_bits(c.bits)),
            TypeInner::Scalar(naga::Scalar {
                kind: ScalarKind::Bool,
                ..
            }) if c.bits <= 1 => f64::from(c.bits),
            TypeInner::Scalar(naga::Scalar {
                kind: ScalarKind::Bool,
                ..
            }) => {
                return Err(fail(format!(
                    "constant {} is a bool, set to {} (0 or 1)",
                    c.id, c.bits
                )));
            }
            ref other => {
                return Err(fail(format!(
                    "constant {} is a {other:?} in the shader; a Constant sets 32-bit and bool ones",
                    c.id
                )));
            }
        };
        constants.insert(c.id.to_string(), value);
    }
    let (module, info) = naga::back::pipeline_constants::process_overrides(
        &module,
        &info,
        Some((st, entry)),
        &constants,
    )
    .map_err(|e| fail(format!("specializing it: {}", chain(&e))))?;
    let Some(ep) = module.entry_points.first() else {
        return Err(fail(format!("no entry point {entry:?} after specializing")));
    };

    // Its resources, against the program's.
    let gctx = module.to_ctx();
    let mut workgroup_memory = 0u64;
    let mut push = 0u32;
    for (_, g) in module.global_variables.iter() {
        let name = g.name.as_deref().unwrap_or("?");
        let inner = &module.types[g.ty].inner;
        let writes =
            |access: naga::StorageAccess| !access.difference(naga::StorageAccess::LOAD).is_empty();
        let (kind, need) = match g.space {
            AddressSpace::Function | AddressSpace::Private => continue,
            AddressSpace::WorkGroup => {
                workgroup_memory += u64::from(inner.size(gctx)).next_multiple_of(16);
                continue;
            }
            AddressSpace::Immediate => {
                push = push.max(inner.size(gctx));
                continue;
            }
            AddressSpace::Uniform => (
                BindingKind::UniformBuffer,
                Need::Buffer {
                    min: u64::from(inner.size(gctx)),
                },
            ),
            AddressSpace::Storage { access } => {
                if stage != crate::validate::Stage::Compute && writes(access) {
                    return Err(fail(format!(
                        "the {} stage writes storage buffer `{name}`, which only compute \
                         shaders do here (declare it `read`)",
                        stage.name()
                    )));
                }
                (
                    BindingKind::StorageBuffer,
                    Need::Buffer {
                        min: u64::from(inner.size(gctx)),
                    },
                )
            }
            AddressSpace::Handle => match *inner {
                TypeInner::Sampler { comparison: false } => (BindingKind::Sampler, Need::Any),
                TypeInner::Image {
                    dim,
                    arrayed,
                    class,
                } => {
                    let dim = match (dim, arrayed) {
                        (ImageDimension::D2, false) => Dim::D2,
                        (ImageDimension::D2, true) => Dim::D2Array,
                        (ImageDimension::Cube, false) => Dim::Cube,
                        (ImageDimension::D3, false) => Dim::D3,
                        _ => {
                            return Err(fail(format!(
                                "image `{name}` is {dim:?}{}, which seam's images are not",
                                if arrayed { ", arrayed" } else { "" }
                            )));
                        }
                    };
                    let (kind, multi, class, storage) = match class {
                        ImageClass::Sampled { kind, multi } => {
                            let class = match kind {
                                ScalarKind::Float => Class::Float,
                                ScalarKind::Sint => Class::Sint,
                                ScalarKind::Uint => Class::Uint,
                                _ => return Err(fail(format!("image `{name}` holds {kind:?}"))),
                            };
                            (BindingKind::Texture, multi, class, None)
                        }
                        ImageClass::Depth { multi } => {
                            (BindingKind::Texture, multi, Class::Depth, None)
                        }
                        ImageClass::Storage { format, access } => {
                            let Some(f) = storage_format(format) else {
                                return Err(fail(format!(
                                    "storage image `{name}` is {format:?}, which is not a seam Format"
                                )));
                            };
                            if stage != crate::validate::Stage::Compute && writes(access) {
                                return Err(fail(format!(
                                    "the {} stage writes storage image `{name}`, which only \
                                     compute shaders do here",
                                    stage.name()
                                )));
                            }
                            (BindingKind::StorageImage, false, Class::of(f), Some(f))
                        }
                        ImageClass::External => {
                            return Err(fail(format!("image `{name}` is an external texture")));
                        }
                    };
                    if multi && dim != Dim::D2 {
                        return Err(fail(format!("image `{name}` is multisampled and not flat")));
                    }
                    (
                        kind,
                        Need::Image {
                            dim,
                            multi,
                            class,
                            storage,
                        },
                    )
                }
                _ => {
                    return Err(fail(format!(
                        "resource `{name}` is a {inner:?}, which seam does not bind \
                         (comparison samplers and binding arrays included)"
                    )));
                }
            },
            _ => {
                return Err(fail(format!(
                    "`{name}` is in the {:?} address space, which seam's programs do not use",
                    g.space
                )));
            }
        };
        let Some(rb) = g.binding else {
            return Err(fail(format!("resource `{name}` has no binding")));
        };
        if rb.group != 0 || rb.binding as usize >= op.bindings.len() {
            return Err(fail(format!(
                "the shader reads `{name}` at set {}, binding {}, which the program does not \
                 declare (it has bindings 0..{} in set 0)",
                rb.group,
                rb.binding,
                op.bindings.len()
            )));
        }
        let want = op.bindings[rb.binding as usize];
        if want != kind {
            return Err(fail(format!(
                "binding {} is a {want:?} in the program, and the shader reads it (`{name}`) \
                 as a {kind:?}",
                rb.binding
            )));
        }
        let slot = crate::validate::first_slot(op, rb.binding);
        let merged = match (needs[slot], need) {
            (Need::Any, n) => n,
            (Need::Buffer { min: a }, Need::Buffer { min: b }) => Need::Buffer { min: a.max(b) },
            (a, b) if a == b => a,
            _ => {
                return Err(fail(format!(
                    "the stages read binding {} as different images",
                    rb.binding
                )));
            }
        };
        needs[slot] = merged;
    }
    if push > op.push_constants {
        return Err(fail(format!(
            "the shader's push constants are {push} bytes, the program takes {}",
            op.push_constants
        )));
    }
    if workgroup_memory > u64::from(limits.workgroup_memory) {
        return Err(fail(format!(
            "the shader's workgroup memory is about {workgroup_memory} bytes, more than the \
             device's {} (Limits::workgroup_memory)",
            limits.workgroup_memory
        )));
    }

    // Its inputs and outputs.
    let follow = || fail("an input or output seam does not follow".into());
    let inputs = locations(
        &module,
        ep.function
            .arguments
            .iter()
            .map(|a| (a.ty, a.binding.clone())),
    )
    .ok_or_else(follow)?;
    let outputs = locations(
        &module,
        ep.function.result.iter().map(|r| (r.ty, r.binding.clone())),
    )
    .ok_or_else(follow)?;
    if let crate::ProgramKind::Draw(p) = op.kind {
        match stage {
            crate::validate::Stage::Vertex => {
                for (location, ty) in &inputs {
                    let attr = p
                        .vertex_buffers
                        .iter()
                        .flatten()
                        .flat_map(|l| l.attrs)
                        .find(|a| a.location == *location);
                    let Some(attr) = attr else {
                        return Err(fail(format!(
                            "the vertex shader reads location {location}, which no vertex \
                             attribute gives"
                        )));
                    };
                    if scalar(ty).map(|s| (s.kind, s.width)) != Some((attr_kind(attr.format), 4)) {
                        return Err(fail(format!(
                            "the vertex shader reads location {location} as {ty:?}, the \
                             attribute is {:?}",
                            attr.format
                        )));
                    }
                }
                if let Some((l, _)) = outputs.iter().find(|(l, _)| *l >= INTERSTAGE_LOCATIONS) {
                    return Err(fail(format!(
                        "the vertex shader writes location {l}; locations below \
                         {INTERSTAGE_LOCATIONS} reach every device"
                    )));
                }
            }
            crate::validate::Stage::Fragment => {
                for (location, ty) in &outputs {
                    let target = p.targets.get(*location as usize).copied().flatten();
                    let Some(target) = target else {
                        return Err(fail(format!(
                            "the fragment shader writes location {location}, which is not one \
                             of the program's targets"
                        )));
                    };
                    if scalar(ty).map(|s| s.kind) != Some(format_kind(target.format)) {
                        return Err(fail(format!(
                            "the fragment shader writes {ty:?} to target {location}, which is \
                             {:?}",
                            target.format
                        )));
                    }
                }
                if let Some((l, _)) = inputs.iter().find(|(l, _)| *l >= INTERSTAGE_LOCATIONS) {
                    return Err(fail(format!(
                        "the fragment shader reads location {l}; locations below \
                         {INTERSTAGE_LOCATIONS} reach every device"
                    )));
                }
            }
            crate::validate::Stage::Compute => {}
        }
    }

    // naga's SPIR-V, bounds-checked, and its needs checked.
    let mut options = naga::back::spv::Options::default();
    options.flags.remove(naga::back::spv::WriterFlags::DEBUG);
    options.flags |= naga::back::spv::WriterFlags::FORCE_POINT_SIZE;
    let checked = naga::proc::BoundsCheckPolicy::ReadZeroSkipWrite;
    options.bounds_check_policies = naga::proc::BoundsCheckPolicies {
        index: checked,
        buffer: checked,
        image_load: checked,
        binding_array: checked,
    };
    let pipeline = naga::back::spv::PipelineOptions {
        shader_stage: st,
        entry_point: entry.into(),
    };
    let words = naga::back::spv::write_vec(&module, &info, &options, Some(&pipeline))
        .map_err(|e| fail(format!("naga cannot write it as SPIR-V: {}", chain(&e))))?;
    needs_only_core(&words).map_err(fail)?;
    // Which texture it samples with which sampler: a linear sampler's
    // texture must filter linearly, checked when it runs.
    let binding = |h: naga::Handle<naga::GlobalVariable>| {
        module.global_variables[h].binding.map(|b| b.binding)
    };
    let sampled = info
        .get_entry_point(0)
        .sampling_set
        .iter()
        .filter_map(|k| Some((binding(k.image)?, binding(k.sampler)?)))
        .collect();
    Ok(Prepared {
        words,
        sampled,
        inputs,
        outputs,
    })
}

/// That `words` (naga's) declare only the capabilities and extensions
/// every Vulkan 1.3 device has.
#[cfg(feature = "naga")]
fn needs_only_core(words: &[u32]) -> Result<(), String> {
    let mut at = 5;
    while at < words.len() {
        let count = ((words[at] >> 16) as usize).max(1);
        let inst = &words[at..(at + count).min(words.len())];
        match inst[0] & 0xffff {
            // OpCapability
            17 => {
                let cap = inst.get(1).copied().unwrap_or(u32::MAX);
                if !CAPABILITIES.contains(&cap) {
                    return Err(format!(
                        "the shader needs SPIR-V capability {cap}, which not every device has"
                    ));
                }
            }
            // OpExtension
            10 => {
                let name: Vec<u8> = inst[1..]
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .take_while(|&b| b != 0)
                    .collect();
                if !EXTENSIONS.contains(&name.as_slice()) {
                    return Err(format!(
                        "the shader needs SPIR-V extension \"{}\", which not every device has",
                        name.escape_ascii()
                    ));
                }
            }
            _ => {}
        }
        at += count;
    }
    Ok(())
}

/// Checks that a fragment stage's inputs are a vertex stage's outputs, of
/// the same types.
#[cfg(feature = "naga")]
pub(crate) fn interface(
    label: &str,
    vertex: &Prepared,
    fragment: &Prepared,
) -> Result<(), crate::GpuError> {
    for (location, ty) in &fragment.inputs {
        match vertex.outputs.iter().find(|(l, _)| l == location) {
            Some((_, out)) if out == ty => {}
            Some((_, out)) => {
                return Err(crate::invalid(format!(
                    "program `{label}`: the vertex shader writes location {location} as \
                     {out:?}, the fragment shader reads {ty:?}"
                )));
            }
            None => {
                return Err(crate::invalid(format!(
                    "program `{label}`: the fragment shader reads location {location}, which \
                     the vertex shader does not write"
                )));
            }
        }
    }
    Ok(())
}
