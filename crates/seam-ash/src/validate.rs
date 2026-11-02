//! The checks every handler makes before an operation, so that a mistake
//! fails the same way on [`SimGpu`](crate::SimGpu) as on real Vulkan, and
//! never reaches the driver.

use std::borrow::Cow;
use std::format;
use std::string::String;
use std::vec::Vec;

use crate::{
    Bind, BindingKind, BufferUsage, CopyBuffer, CreateBuffer, CreateImage, CreateProgram,
    DepthLoad, Dispatch, Draw, DrawInfo, Format, GpuError, ImageKind, ImageUsage, ProgramKind,
    ResInfo, Step, Topology, invalid,
};

/// Looks resources up by ID.
pub(crate) trait Lookup {
    fn info(&self, id: u64) -> Option<&ResInfo>;
    /// The device's limits, for the checks that need them.
    fn limits(&self) -> &crate::Limits;
    /// Whether image `id` (of `format`) can be sampled with a linear
    /// filter: its format features, for the tiling it has, include
    /// `SAMPLED_IMAGE_FILTER_LINEAR`.
    fn filters_linearly(&self, id: u64, format: Format) -> bool;
}

/// Whether every Vulkan 1.3 device filters `format` linearly, in optimal
/// tiling: the specification's required format support. Integer, depth,
/// 32-bit float and 16-bit normalized formats are not required to; the
/// 8-bit, 16-bit float and packed colour formats are, and the
/// BC-compressed ones where the device has them at all.
pub(crate) const fn filters_linearly_everywhere(format: Format) -> bool {
    use Format as F;
    match format {
        F::R8Unorm
        | F::Rg8Unorm
        | F::Rgba8Unorm
        | F::Rgba8Snorm
        | F::Bgra8Unorm
        | F::Rgba8Srgb
        | F::Bgra8Srgb
        | F::R16Float
        | F::Rg16Float
        | F::Rgba16Float
        | F::Rgb10A2Unorm
        | F::Rg11B10Float
        | F::Bc1Unorm
        | F::Bc1Srgb
        | F::Bc3Unorm
        | F::Bc3Srgb
        | F::Bc4Unorm
        | F::Bc5Unorm
        | F::Bc6hUfloat
        | F::Bc7Unorm
        | F::Bc7Srgb => true,
        F::R8Uint
        | F::Rgba8Uint
        | F::R16Unorm
        | F::Rgba16Unorm
        | F::R16Uint
        | F::R32Float
        | F::Rg32Float
        | F::Rgba32Float
        | F::R32Uint
        | F::Rg32Uint
        | F::Rgba32Uint
        | F::R32Sint
        | F::D16Unorm
        | F::D32Float
        | F::D24UnormS8Uint
        | F::D32FloatS8Uint => false,
    }
}

/// Every [`Format`], in declaration order: `FORMATS[f as usize] == f`.
pub(crate) const FORMATS: [Format; 37] = {
    use Format as F;
    [
        F::R8Unorm,
        F::Rg8Unorm,
        F::Rgba8Unorm,
        F::Rgba8Snorm,
        F::Bgra8Unorm,
        F::Rgba8Srgb,
        F::Bgra8Srgb,
        F::R8Uint,
        F::Rgba8Uint,
        F::R16Unorm,
        F::Rgba16Unorm,
        F::R16Float,
        F::Rg16Float,
        F::Rgba16Float,
        F::R16Uint,
        F::R32Float,
        F::Rg32Float,
        F::Rgba32Float,
        F::R32Uint,
        F::Rg32Uint,
        F::Rgba32Uint,
        F::R32Sint,
        F::Rgb10A2Unorm,
        F::Rg11B10Float,
        F::D16Unorm,
        F::D32Float,
        F::D24UnormS8Uint,
        F::D32FloatS8Uint,
        F::Bc1Unorm,
        F::Bc1Srgb,
        F::Bc3Unorm,
        F::Bc3Srgb,
        F::Bc4Unorm,
        F::Bc5Unorm,
        F::Bc6hUfloat,
        F::Bc7Unorm,
        F::Bc7Srgb,
    ]
};

const _: () = {
    let mut i = 0;
    while i < FORMATS.len() {
        assert!(FORMATS[i] as usize == i, "FORMATS is in declaration order");
        i += 1;
    }
    assert!(Format::Bc7Srgb as usize + 1 == FORMATS.len(), "FORMATS has them all");
};

/// Which formats a device draws into, in optimal tiling: per format, the
/// bits [`Attachable::COLOR`], [`Attachable::BLEND`] and
/// [`Attachable::DEPTH`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Attachable([u8; FORMATS.len()]);

impl Attachable {
    /// `COLOR_ATTACHMENT`.
    pub(crate) const COLOR: u8 = 1;
    /// `COLOR_ATTACHMENT_BLEND`.
    pub(crate) const BLEND: u8 = 2;
    /// `DEPTH_STENCIL_ATTACHMENT`.
    pub(crate) const DEPTH: u8 = 4;

    /// Each format's bits, as `of` gives them.
    #[cfg_attr(not(feature = "ash"), allow(dead_code))]
    pub(crate) fn of(of: impl Fn(Format) -> u8) -> Self {
        Self(FORMATS.map(of))
    }

    /// What every Vulkan 1.3 device draws into: the specification's
    /// required format support. Its colour formats are the 8-bit
    /// unsigned normalized and sRGB ones, `A2B10G10R10`, the 16-bit
    /// float ones (blending, all of these), and the integer and 32-bit
    /// float ones (not blending); not `Rgba8Snorm`, the 16-bit normalized
    /// ones or `Rg11B10Float`. Of depth it requires `D16Unorm`, one of
    /// `X8_D24` and `D32Float`, and one of `D24UnormS8Uint` and
    /// `D32FloatS8Uint`: [`SimGpu`](crate::SimGpu) takes the 32-bit float
    /// ones (as AMD's and Apple's devices do), so refuses
    /// `D24UnormS8Uint`.
    pub(crate) const MINIMUM: Self = {
        use Format as F;
        let mut bits = [0u8; FORMATS.len()];
        let mut i = 0;
        while i < FORMATS.len() {
            bits[i] = match FORMATS[i] {
                F::R8Unorm
                | F::Rg8Unorm
                | F::Rgba8Unorm
                | F::Bgra8Unorm
                | F::Rgba8Srgb
                | F::Bgra8Srgb
                | F::R16Float
                | F::Rg16Float
                | F::Rgba16Float
                | F::Rgb10A2Unorm => Self::COLOR | Self::BLEND,
                F::R8Uint
                | F::Rgba8Uint
                | F::R16Uint
                | F::R32Float
                | F::Rg32Float
                | F::Rgba32Float
                | F::R32Uint
                | F::Rg32Uint
                | F::Rgba32Uint
                | F::R32Sint => Self::COLOR,
                F::D16Unorm | F::D32Float | F::D32FloatS8Uint => Self::DEPTH,
                _ => 0,
            };
            i += 1;
        }
        Self(bits)
    };

    fn has(&self, format: Format, bits: u8) -> bool {
        self.0[format as usize] & bits == bits
    }
}

/// What a device can do, for the checks of a program made on it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Caps {
    pub limits: crate::Limits,
    pub features: crate::GpuFeatures,
    pub formats: Attachable,
}

impl Caps {
    /// [`SimGpu`](crate::SimGpu)'s: the least device's limits and
    /// formats, and every feature.
    pub(crate) const SIM: Self = Self {
        limits: crate::Limits::MINIMUM,
        features: crate::GpuFeatures::ALL,
        formats: Attachable::MINIMUM,
    };
}

fn gone(what: &str, id: u64) -> GpuError {
    invalid(format!(
        "{what} {id} does not exist (or its scope has closed)"
    ))
}

pub(crate) fn buffer(l: &impl Lookup, id: u64) -> Result<(u64, BufferUsage), GpuError> {
    match l.info(id) {
        Some(ResInfo::Buffer { size, usage }) => Ok((*size, *usage)),
        _ => Err(gone("buffer", id)),
    }
}

pub(crate) fn image(l: &impl Lookup, id: u64) -> Result<CreateImage, GpuError> {
    match l.info(id) {
        Some(ResInfo::Image(op)) => Ok(*op),
        _ => Err(gone("image", id)),
    }
}

pub(crate) fn sampler(l: &impl Lookup, id: u64) -> Result<crate::CreateSampler, GpuError> {
    match l.info(id) {
        Some(ResInfo::Sampler(s)) => Ok(*s),
        _ => Err(gone("sampler", id)),
    }
}

/// Queries `id`: their kind and which slots are written.
pub(crate) fn queries(l: &impl Lookup, id: u64) -> Result<(crate::QueryKind, &[bool]), GpuError> {
    match l.info(id) {
        Some(ResInfo::Queries { kind, written }) => Ok((*kind, written)),
        _ => Err(gone("queries", id)),
    }
}

pub(crate) fn create_queries(op: &crate::CreateQueries) -> Result<(), GpuError> {
    if op.count == 0 || op.count > 4096 {
        return Err(invalid("queries come 1 to 4096 at a time"));
    }
    Ok(())
}

/// Slot `index` of queries `id`, of `kind`.
pub(crate) fn query_slot(
    l: &impl Lookup,
    what: &str,
    (id, index): (u64, u32),
    kind: crate::QueryKind,
) -> Result<(), GpuError> {
    let (is, written) = queries(l, id)?;
    if is != kind {
        return Err(invalid(format!(
            "{what}: these are {is:?} queries, not {kind:?}"
        )));
    }
    if index as usize >= written.len() {
        return Err(invalid(format!(
            "{what}: slot {index} of {} queries",
            written.len()
        )));
    }
    Ok(())
}

pub(crate) fn read_queries(l: &impl Lookup, op: &crate::ReadQueries<'_>) -> Result<(), GpuError> {
    let (_, written) = queries(l, op.queries.raw())?;
    let end = u64::from(op.first) + op.out.len() as u64;
    if end > written.len() as u64 {
        return Err(invalid(format!(
            "read queries: slots {}..{end} of {}",
            op.first,
            written.len()
        )));
    }
    let from = op.first as usize;
    if let Some(i) = written[from..from + op.out.len()].iter().position(|w| !w) {
        return Err(invalid(format!(
            "read queries: slot {} was never written",
            from + i
        )));
    }
    Ok(())
}

pub(crate) fn address(l: &impl Lookup, op: &crate::BufferAddress) -> Result<(), GpuError> {
    let (_, usage) = buffer(l, op.0.raw())?;
    if !usage.contains(BufferUsage::ADDRESS) {
        return Err(invalid(
            "address: the buffer was not created with BufferUsage::ADDRESS",
        ));
    }
    Ok(())
}

/// Swapchain `id`: its images' description, and the frame it lent.
pub(crate) fn swapchain(l: &impl Lookup, id: u64) -> Result<(CreateImage, Option<u64>), GpuError> {
    match l.info(id) {
        Some(ResInfo::Swapchain {
            width,
            height,
            format,
            usage,
            lent,
        }) => Ok((
            CreateImage::new(*width, *height, *format, *usage | ImageUsage::TARGET),
            *lent,
        )),
        _ => Err(gone("swapchain", id)),
    }
}

pub(crate) fn create_swapchain(op: &crate::CreateSwapchain) -> Result<(), GpuError> {
    if op.width == 0 || op.height == 0 {
        return Err(invalid("a swapchain needs at least one pixel"));
    }
    if op.format.is_depth() || op.format.is_compressed() || op.format.is_integer() {
        return Err(invalid(format!(
            "a swapchain's images are colour: not {:?}",
            op.format
        )));
    }
    Ok(())
}

pub(crate) fn next_frame(l: &impl Lookup, op: &crate::NextFrame) -> Result<CreateImage, GpuError> {
    let (image, lent) = swapchain(l, op.0.raw())?;
    if lent.is_some() {
        return Err(invalid(
            "next frame: present the frame the swapchain lent first",
        ));
    }
    Ok(image)
}

pub(crate) fn present(l: &impl Lookup, op: &crate::Present) -> Result<u64, GpuError> {
    match swapchain(l, op.0.raw())?.1 {
        Some(image) => Ok(image),
        None => Err(invalid(
            "present: no frame to present (NextFrame lends one)",
        )),
    }
}

pub(crate) fn resize(l: &impl Lookup, op: &crate::ResizeSwapchain) -> Result<(), GpuError> {
    let (_, lent) = swapchain(l, op.swapchain.raw())?;
    if lent.is_some() {
        return Err(invalid(
            "resize: present the frame the swapchain lent first",
        ));
    }
    if op.width == 0 || op.height == 0 {
        return Err(invalid("a swapchain needs at least one pixel"));
    }
    Ok(())
}

pub(crate) struct ProgramInfo<'a> {
    pub label: &'a str,
    pub compute: bool,
    pub bindings: &'a [BindingKind],
    pub slots: &'a [(u32, u32)],
    pub push_constants: u32,
    pub draw: Option<&'a DrawInfo>,
    pub needs: &'a [Need],
    pub filtered: &'a [(usize, usize)],
}

pub(crate) fn program(l: &impl Lookup, id: u64) -> Result<ProgramInfo<'_>, GpuError> {
    match l.info(id) {
        Some(ResInfo::Program {
            label,
            compute,
            bindings,
            slots,
            push_constants,
            draw,
            needs,
            filtered,
            ..
        }) => Ok(ProgramInfo {
            label,
            compute: *compute,
            bindings,
            slots,
            push_constants: *push_constants,
            draw: draw.as_ref(),
            needs,
            filtered,
        }),
        _ => Err(gone("program", id)),
    }
}

fn range(what: &str, offset: u64, len: u64, size: u64) -> Result<(), GpuError> {
    match offset.checked_add(len) {
        Some(end) if end <= size => Ok(()),
        _ => Err(invalid(format!(
            "{what}: bytes {offset}..{} are outside the buffer's {size}",
            offset.saturating_add(len)
        ))),
    }
}

pub(crate) fn create_buffer(op: &CreateBuffer) -> Result<(), GpuError> {
    if op.size == 0 {
        return Err(invalid("a buffer needs at least one byte"));
    }
    Ok(())
}

fn valid_samples(n: u32) -> bool {
    n.is_power_of_two() && n <= 64
}

pub(crate) fn create_image(op: &CreateImage) -> Result<(), GpuError> {
    if op.width == 0 || op.height == 0 || op.depth == 0 || op.layers == 0 {
        return Err(invalid("an image needs at least one pixel and one layer"));
    }
    let (w, h, d) = op.extent(0);
    let largest = w.max(h).max(d);
    if op.mips == 0 || op.mips > 32 - largest.leading_zeros() {
        return Err(invalid(format!(
            "a {w}x{h}x{d} image has 1 to {} mip levels, not {}",
            32 - largest.leading_zeros(),
            op.mips
        )));
    }
    if !valid_samples(op.samples) {
        return Err(invalid(format!(
            "samples are a power of two, at most 64, not {}",
            op.samples
        )));
    }
    if op.samples > 1 {
        if op.mips > 1 || op.kind != ImageKind::D2 {
            return Err(invalid("a multisampled image is flat, with one mip level"));
        }
        if !op.usage.contains(ImageUsage::TARGET) {
            return Err(invalid("a multisampled image is a draw target"));
        }
    }
    match op.kind {
        ImageKind::D2 if op.depth != 1 => {
            return Err(invalid("a flat image has a depth of 1: use ImageKind::D3"));
        }
        ImageKind::Cube if op.width != op.height || !op.layers.is_multiple_of(6) => {
            return Err(invalid(
                "a cube's faces are square, and it has six layers per cube",
            ));
        }
        ImageKind::Cube if op.depth != 1 => {
            return Err(invalid("a cube has a depth of 1"));
        }
        ImageKind::D3 if op.layers != 1 => {
            return Err(invalid("a volume has one layer"));
        }
        _ => {}
    }
    if op.format.is_compressed() && op.usage.contains(ImageUsage::TARGET) {
        return Err(invalid(format!(
            "{:?} images cannot be drawn into",
            op.format
        )));
    }
    if op.format.is_compressed() && op.usage.contains(ImageUsage::STORAGE) {
        return Err(invalid(format!(
            "{:?} images cannot be storage images",
            op.format
        )));
    }
    if op.format.is_depth() && op.usage.contains(ImageUsage::STORAGE) {
        return Err(invalid("depth images cannot be storage images"));
    }
    if op.format.is_depth() && op.kind == ImageKind::D3 {
        return Err(invalid("depth images are flat or cubes"));
    }
    Ok(())
}

/// A program's bindings one element at a time: each kind, and its binding
/// and element.
pub(crate) fn slots(op: &CreateProgram<'_>) -> (Vec<BindingKind>, Vec<(u32, u32)>) {
    let mut kinds = Vec::new();
    let mut slots = Vec::new();
    for (i, kind) in op.bindings.iter().enumerate() {
        for e in 0..op.counts.get(i).copied().unwrap_or(1) {
            kinds.push(*kind);
            slots.push((i as u32, e));
        }
    }
    (kinds, slots)
}

/// The SPIR-V magic number, the first word of every module.
const MAGIC: u32 = 0x0723_0203;

/// Opcodes and operands seam reads.
mod spv {
    pub const ENTRY_POINT: u32 = 15;
    pub const EXECUTION_MODE: u32 = 16;
    pub const EXECUTION_MODE_ID: u32 = 331;
    pub const TYPE_BOOL: u32 = 20;
    pub const TYPE_INT: u32 = 21;
    pub const TYPE_FLOAT: u32 = 22;
    pub const CONSTANT: u32 = 43;
    pub const CONSTANT_COMPOSITE: u32 = 44;
    pub const SPEC_CONSTANT_TRUE: u32 = 48;
    pub const SPEC_CONSTANT_FALSE: u32 = 49;
    pub const SPEC_CONSTANT: u32 = 50;
    pub const SPEC_CONSTANT_COMPOSITE: u32 = 51;
    pub const DECORATE: u32 = 71;
    pub const CAPABILITY: u32 = 17;
    /// Capabilities.
    pub const VULKAN_MEMORY_MODEL: u32 = 5345;
    pub const VULKAN_MEMORY_MODEL_DEVICE_SCOPE: u32 = 5346;
    /// Execution modes.
    pub const LOCAL_SIZE: u32 = 17;
    pub const LOCAL_SIZE_ID: u32 = 38;
    /// Decorations.
    pub const SPEC_ID: u32 = 1;
    pub const BUILT_IN: u32 = 11;
    /// The `WorkgroupSize` built-in.
    pub const WORKGROUP_SIZE: u32 = 25;
}

/// The SPIR-V execution models a program's stages are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    Vertex,
    Fragment,
    Compute,
}

impl Stage {
    /// Its `ExecutionModel` operand.
    const fn model(self) -> u32 {
        match self {
            Self::Vertex => 0,
            Self::Fragment => 4,
            Self::Compute => 5,
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Vertex => "Vertex",
            Self::Fragment => "Fragment",
            Self::Compute => "GLCompute",
        }
    }
}

/// The instructions of `spirv`, after its header, checked to be whole: an
/// error, starting `what`, names what is wrong. Each item is an
/// instruction's words, its opcode first.
fn instructions<'a>(
    spirv: &'a [u32],
    what: &str,
) -> Result<impl Iterator<Item = &'a [u32]> + Clone, GpuError> {
    if spirv.is_empty() {
        return Err(invalid(format!("{what}: there is no SPIR-V")));
    }
    if spirv[0] == MAGIC.swap_bytes() {
        return Err(invalid(format!(
            "{what}: the SPIR-V is in the other byte order; read its bytes as \
             little-endian words (`u32::from_le_bytes`) on a little-endian host"
        )));
    }
    if spirv[0] != MAGIC {
        return Err(invalid(format!(
            "{what}: the code is not SPIR-V (it starts {:#010x}, not the magic \
             number {MAGIC:#010x})",
            spirv[0]
        )));
    }
    let Some(&[_, version, _generator, bound, schema]) = spirv.get(..5) else {
        return Err(invalid(format!(
            "{what}: the SPIR-V ends inside its header"
        )));
    };
    let (major, minor) = ((version >> 16) & 0xff, (version >> 8) & 0xff);
    if version & 0xff00_00ff != 0 || major != 1 || minor > 6 {
        return Err(invalid(format!(
            "{what}: SPIR-V version word {version:#010x} is not 1.0 to 1.6, \
             which Vulkan 1.3 takes"
        )));
    }
    if bound == 0 || schema != 0 {
        return Err(invalid(format!(
            "{what}: the SPIR-V header is malformed (bound {bound}, schema {schema})"
        )));
    }
    // Every instruction's word count, walked to the end: it must land on
    // the end exactly.
    let body = &spirv[5..];
    let mut at = 0;
    while at < body.len() {
        let count = (body[at] >> 16) as usize;
        if count == 0 || count > body.len() - at {
            return Err(invalid(format!(
                "{what}: the SPIR-V is truncated or malformed (an instruction at \
                 word {} claims {count} words, and {} remain)",
                at + 5,
                body.len() - at
            )));
        }
        at += count;
    }
    let mut rest = body;
    Ok(core::iter::from_fn(move || {
        let count = (*rest.first()? >> 16) as usize;
        let (inst, after) = rest.split_at(count);
        rest = after;
        Some(inst)
    }))
}

/// Whether `module` is SPIR-V as far as seam checks it: not empty, the
/// magic number in host byte order, a version Vulkan 1.3 takes (1.0 to
/// 1.6), a sane header, and an instruction stream whose word counts tile
/// it exactly. Not a SPIR-V validator: a module that passes can still be
/// invalid in ways only one (`spirv-val`) finds.
#[cfg(feature = "naga")]
pub(crate) fn module(spirv: &[u32], what: &str) -> Result<(), GpuError> {
    instructions(spirv, what).map(|_| ())
}

/// A literal string's bytes (SPIR-V packs four to a word, the first in the
/// low byte), up to its terminating nul; `None` if it has none.
fn literal(words: &[u32]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for w in words {
        for b in w.to_le_bytes() {
            if b == 0 {
                return Some(out);
            }
            out.push(b);
        }
    }
    None
}

/// A name from a module, quoted with anything unprintable escaped.
fn quoted(name: &[u8]) -> String {
    format!("\"{}\"", name.escape_ascii())
}

/// What one stage's words say, as far as seam reads them.
struct Facts<'a> {
    /// The entry point's `<id>`.
    entry: u32,
    insts: std::vec::Vec<&'a [u32]>,
}

impl Facts<'_> {
    /// The instruction defining `id`, if it is a type or constant.
    fn def(&self, id: u32) -> Option<&[u32]> {
        self.insts.iter().copied().find(|i| {
            let code = i[0] & 0xffff;
            match code {
                spv::TYPE_BOOL | spv::TYPE_INT | spv::TYPE_FLOAT => i.get(1) == Some(&id),
                spv::CONSTANT
                | spv::CONSTANT_COMPOSITE
                | spv::SPEC_CONSTANT
                | spv::SPEC_CONSTANT_TRUE
                | spv::SPEC_CONSTANT_FALSE
                | spv::SPEC_CONSTANT_COMPOSITE
                // OpConstantTrue, OpConstantFalse, OpSpecConstantOp.
                | 41
                | 42
                | 52 => i.get(2) == Some(&id),
                _ => false,
            }
        })
    }

    /// The `SpecId` decorating `id`.
    fn spec_id(&self, id: u32) -> Option<u32> {
        self.insts.iter().find_map(|i| match **i {
            [w, target, spv::SPEC_ID, n] if w & 0xffff == spv::DECORATE && target == id => Some(n),
            _ => None,
        })
    }

    /// The `<id>`s decorated with `SpecId` `n`.
    fn spec_ids(&self, n: u32) -> impl Iterator<Item = u32> + '_ {
        self.insts.iter().filter_map(move |i| match **i {
            [w, target, spv::SPEC_ID, m] if w & 0xffff == spv::DECORATE && m == n => Some(target),
            _ => None,
        })
    }

    /// `id`'s value as a 32-bit integer constant, specialized by
    /// `constants`: `None` if seam cannot tell.
    fn u32(&self, id: u32, constants: &[crate::Constant]) -> Option<u32> {
        let def = self.def(id)?;
        let ty = self.def(*def.get(1)?)?;
        if ty[0] & 0xffff != spv::TYPE_INT || ty.get(2) != Some(&32) {
            return None;
        }
        match def[0] & 0xffff {
            spv::CONSTANT if def.len() == 4 => Some(def[3]),
            spv::SPEC_CONSTANT if def.len() == 4 => {
                let set = self
                    .spec_id(id)
                    .and_then(|n| constants.iter().find(|c| c.id == n));
                Some(set.map_or(def[3], |c| c.bits))
            }
            _ => None,
        }
    }

    /// The workgroup size, as the module gives it: `Err(())` if it is one
    /// seam cannot evaluate, `Ok(None)` if there is none.
    fn workgroup(&self, constants: &[crate::Constant]) -> Result<Option<[u32; 3]>, ()> {
        let three = |ids: &[u32]| -> Result<Option<[u32; 3]>, ()> {
            match *ids {
                [x, y, z] => Ok(Some([
                    self.u32(x, constants).ok_or(())?,
                    self.u32(y, constants).ok_or(())?,
                    self.u32(z, constants).ok_or(())?,
                ])),
                _ => Err(()),
            }
        };
        // The `WorkgroupSize` built-in overrides every execution mode.
        let builtin = self.insts.iter().find_map(|i| match **i {
            [w, target, spv::BUILT_IN, spv::WORKGROUP_SIZE] if w & 0xffff == spv::DECORATE => {
                Some(target)
            }
            _ => None,
        });
        if let Some(id) = builtin {
            let def = self.def(id).ok_or(())?;
            return match def[0] & 0xffff {
                spv::CONSTANT_COMPOSITE | spv::SPEC_CONSTANT_COMPOSITE => three(&def[3..]),
                _ => Err(()),
            };
        }
        for i in &self.insts {
            match (i[0] & 0xffff, i.get(1), i.get(2)) {
                (spv::EXECUTION_MODE, Some(&e), Some(&spv::LOCAL_SIZE)) if e == self.entry => {
                    return match i[3..] {
                        [x, y, z] => Ok(Some([x, y, z])),
                        _ => Err(()),
                    };
                }
                (spv::EXECUTION_MODE_ID, Some(&e), Some(&spv::LOCAL_SIZE_ID))
                    if e == self.entry =>
                {
                    return three(&i[3..]);
                }
                _ => {}
            }
        }
        Ok(None)
    }
}

/// Checks one stage's words: a module (see [`module`]) with an
/// `OpEntryPoint` named `entry` for `stage`; that the Vulkan memory model
/// capabilities it declares are features the device has (else
/// [`GpuError::Unsupported`]); for a compute stage, its workgroup size
/// within the device's limits (where seam can evaluate it; where it
/// cannot, refused if `strict`, the caller's to keep otherwise); and that
/// each of `constants` the module declares is a 32-bit or `bool` one.
pub(crate) fn code(
    spirv: &[u32],
    entry: &str,
    stage: Stage,
    label: &str,
    constants: &[crate::Constant],
    caps: &Caps,
    strict: bool,
) -> Result<(), GpuError> {
    let limits = &caps.limits;
    let what = format!("program `{label}`");
    let insts: Vec<&[u32]> = instructions(spirv, &what)?.collect();
    let mut others = Vec::new();
    let mut found = None;
    for inst in &insts {
        if inst[0] & 0xffff != spv::ENTRY_POINT {
            continue;
        }
        // `OpEntryPoint ExecutionModel %id "name" %interface...`
        let (Some(&model), Some(&id), Some(name)) =
            (inst.get(1), inst.get(2), inst.get(3..).and_then(literal))
        else {
            return Err(invalid(format!(
                "{what}: the SPIR-V has a malformed OpEntryPoint"
            )));
        };
        if name == entry.as_bytes() && model == stage.model() {
            found = Some(id);
            break;
        }
        others.push((model, name));
    }
    let Some(id) = found else {
        let found = if others.is_empty() {
            "none".into()
        } else {
            others
                .iter()
                .map(|(m, n)| {
                    let model = [Stage::Vertex, Stage::Fragment, Stage::Compute]
                        .into_iter()
                        .find(|s| s.model() == *m)
                        .map_or_else(|| format!("model {m}"), |s| s.name().into());
                    format!("{} ({model})", quoted(n))
                })
                .collect::<Vec<String>>()
                .join(", ")
        };
        return Err(invalid(format!(
            "{what}: the SPIR-V has no {} entry point {entry:?} (it has: {found})",
            stage.name()
        )));
    };
    let facts = Facts { entry: id, insts };

    // A capability the device lacks is undefined behaviour.
    for (capability, flag, name, field) in [
        (
            spv::VULKAN_MEMORY_MODEL,
            crate::GpuFeatures::MEMORY_MODEL,
            "VulkanMemoryModel",
            "MEMORY_MODEL",
        ),
        (
            spv::VULKAN_MEMORY_MODEL_DEVICE_SCOPE,
            crate::GpuFeatures::MEMORY_MODEL_DEVICE_SCOPE,
            "VulkanMemoryModelDeviceScope",
            "MEMORY_MODEL_DEVICE_SCOPE",
        ),
    ] {
        let declared = facts.insts.iter().any(
            |i| matches!(**i, [w, c] if w & 0xffff == spv::CAPABILITY && c == capability),
        );
        if declared && !caps.features.contains(flag) {
            return Err(GpuError::Unsupported(format!(
                "{what}: the SPIR-V declares the {name} capability, which this device lacks \
                 (GpuFeatures::{field})"
            )));
        }
    }

    for c in constants {
        for target in facts.spec_ids(c.id) {
            let def = facts.def(target).unwrap_or(&[0]);
            let fits = match def[0] & 0xffff {
                spv::SPEC_CONSTANT_TRUE | spv::SPEC_CONSTANT_FALSE => {
                    if c.bits > 1 {
                        return Err(invalid(format!(
                            "{what}: constant {} is a bool, set to {} (0 or 1)",
                            c.id, c.bits
                        )));
                    }
                    true
                }
                spv::SPEC_CONSTANT => def.get(1).and_then(|&t| facts.def(t)).is_some_and(|ty| {
                    matches!(ty[0] & 0xffff, spv::TYPE_INT | spv::TYPE_FLOAT)
                        && ty.get(2) == Some(&32)
                }),
                _ => false,
            };
            if !fits {
                let ty = def
                    .get(1)
                    .and_then(|&t| facts.def(t))
                    .and_then(|ty| match ty[0] & 0xffff {
                        spv::TYPE_INT => Some(format!("{}-bit integer", ty.get(2)?)),
                        spv::TYPE_FLOAT => Some(format!("{}-bit float", ty.get(2)?)),
                        _ => None,
                    })
                    .unwrap_or_else(|| "not a scalar".into());
                return Err(invalid(format!(
                    "{what}: specialization constant {} is a {ty} in the shader; a Constant \
                     sets 32-bit and bool ones",
                    c.id
                )));
            }
        }
    }

    if stage == Stage::Compute {
        match facts.workgroup(constants) {
            Ok(Some(size)) => workgroup_size(&what, size, limits)?,
            Ok(None) if strict => {
                return Err(invalid(format!("{what}: the shader has no workgroup size")));
            }
            Err(()) if strict => {
                return Err(invalid(format!(
                    "{what}: the shader's workgroup size is not one seam can evaluate"
                )));
            }
            Ok(None) | Err(()) => {}
        }
    }
    Ok(())
}

/// That a workgroup of `size` is within what the device runs
/// (`maxComputeWorkGroupSize`, `maxComputeWorkGroupInvocations`).
fn workgroup_size(what: &str, size: [u32; 3], limits: &crate::Limits) -> Result<(), GpuError> {
    let max = limits.workgroup_size;
    if size.contains(&0) || size.iter().zip(max).any(|(&s, m)| s > m) {
        return Err(invalid(format!(
            "{what}: a workgroup of {size:?} is outside the device's 1 to {max:?} \
             (Limits::workgroup_size)"
        )));
    }
    let n: u64 = size.iter().map(|&s| u64::from(s)).product();
    if n > u64::from(limits.workgroup_invocations) {
        return Err(invalid(format!(
            "{what}: a workgroup of {size:?} is {n} invocations, more than the device's {} \
             (Limits::workgroup_invocations)",
            limits.workgroup_invocations
        )));
    }
    Ok(())
}

/// That a dispatch of `groups` workgroups is within what the device
/// dispatches (`maxComputeWorkGroupCount`).
pub(crate) fn groups(l: &impl Lookup, what: &str, groups: [u32; 3]) -> Result<(), GpuError> {
    let max = l.limits().workgroups;
    if groups.iter().zip(max).any(|(&g, m)| g > m) {
        return Err(invalid(format!(
            "{what}: {groups:?} workgroups is more than the device dispatches ({max:?}); \
             `groups` counts workgroups, not invocations"
        )));
    }
    Ok(())
}

/// What a checked shader reads a binding element as: checked against what
/// is bound to it, each time it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(feature = "naga"), allow(dead_code))]
pub(crate) enum Need {
    /// Anything of the binding's kind: what the caller of
    /// [`Spirv::new_unchecked`](crate::Spirv::new_unchecked) promised, or
    /// a binding the shader does not read.
    Any,
    /// A buffer of at least `min` bytes.
    Buffer { min: u64 },
    /// An image of this shape.
    Image {
        dim: Dim,
        multi: bool,
        class: Class,
        /// A storage image's format.
        storage: Option<Format>,
    },
}

/// An image view's shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(feature = "naga"), allow(dead_code))]
pub(crate) enum Dim {
    D2,
    D2Array,
    Cube,
    D3,
}

/// What an image holds, as a shader reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(feature = "naga"), allow(dead_code))]
pub(crate) enum Class {
    Float,
    Sint,
    Uint,
    Depth,
}

impl Class {
    #[cfg_attr(not(feature = "naga"), allow(dead_code))]
    pub(crate) const fn of(f: Format) -> Self {
        match f {
            Format::R32Sint => Self::Sint,
            f if f.is_integer() => Self::Uint,
            _ => Self::Float,
        }
    }
}

/// That `img` is what `need` says.
fn fits(img: &CreateImage, dim: Dim, multi: bool, class: Class, storage: Option<Format>) -> bool {
    let shape = match dim {
        Dim::D2 => img.kind == ImageKind::D2 && img.layers == 1,
        Dim::D2Array => img.kind == ImageKind::D2 && img.layers > 1,
        Dim::Cube => img.kind == ImageKind::Cube && img.layers == 6,
        Dim::D3 => img.kind == ImageKind::D3,
    };
    let holds = match class {
        Class::Depth => img.format.is_depth(),
        Class::Float => !img.format.is_integer(),
        c => !img.format.is_depth() && img.format.is_integer() && Class::of(img.format) == c,
    };
    shape && holds && (img.samples > 1) == multi && storage.is_none_or(|f| f == img.format)
}

/// The slot of binding `b`'s first element.
#[cfg_attr(not(feature = "naga"), allow(dead_code))]
pub(crate) fn first_slot(op: &CreateProgram<'_>, b: u32) -> usize {
    op.counts
        .iter()
        .take(b as usize)
        .map(|&n| n as usize)
        .sum::<usize>()
        + if op.counts.is_empty() { b as usize } else { 0 }
}

/// One stage's code, ready for the driver: its words, and whether the
/// program's specialization constants are given to the driver for it
/// (they are not for a checked [`Shader`](crate::Shader), whose words
/// naga has written with them set).
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "ash"), allow(dead_code))]
pub(crate) struct StageCode<'a> {
    pub words: Cow<'a, [u32]>,
    pub specialize: bool,
}

/// A program, checked: each stage's code (one for compute, the vertex
/// then the fragment stage for a draw), and what each binding element
/// needs. Made only by [`create_program`].
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "ash"), allow(dead_code))]
pub(crate) struct Prepared<'a> {
    pub stages: Vec<StageCode<'a>>,
    pub needs: Vec<Need>,
    /// The texture and sampler elements, by slot, the program may sample
    /// the one with the other.
    pub filtered: Vec<(usize, usize)>,
}

/// Checks a program, against the device's `limits`, and readies its code.
pub(crate) fn create_program<'a>(
    op: &CreateProgram<'a>,
    caps: &Caps,
) -> Result<Prepared<'a>, GpuError> {
    let label = op.label;
    let limits = &caps.limits;
    shape(op, limits)?;
    attachments(op, caps)?;
    descriptors(op, limits)?;
    let (kinds, _) = slots(op);
    let kinds = &kinds;
    let of = |kind: BindingKind| (0..kinds.len()).filter(move |&i| kinds[i] == kind);
    let mut filtered: Vec<(usize, usize)> = Vec::new();
    let stages: Vec<(crate::Spirv<'a>, &str, Stage)> = match op.kind {
        ProgramKind::Compute { spirv, entry } => vec![(spirv, entry, Stage::Compute)],
        ProgramKind::Draw(p) => vec![
            (p.vertex, p.vertex_entry, Stage::Vertex),
            (p.fragment, p.fragment_entry, Stage::Fragment),
        ],
    };
    #[cfg_attr(not(feature = "naga"), allow(unused_mut))]
    let mut needs = vec![Need::Any; slots(op).0.len()];
    let mut out = Vec::new();
    #[cfg(feature = "naga")]
    let mut checked = Vec::new();
    for (code_, entry, stage) in stages {
        if entry.contains('\0') {
            return Err(invalid(format!(
                "program `{label}`: entry point {entry:?} holds a NUL byte, which no SPIR-V \
                 name does"
            )));
        }
        let stage_code = match code_.0 {
            crate::shader::Code::Unchecked(words) => {
                code(words, entry, stage, label, op.constants, caps, false)?;
                // Which texture it samples with which sampler is not
                // known: any with any.
                for t in of(BindingKind::Texture) {
                    filtered.extend(of(BindingKind::Sampler).map(|s| (t, s)));
                }
                StageCode {
                    words: Cow::Borrowed(words),
                    specialize: true,
                }
            }
            #[cfg(feature = "naga")]
            crate::shader::Code::Checked(shader) => {
                let mut p = crate::shader::prepare(shader, op, entry, stage, limits, &mut needs)?;
                code(&p.words, entry, stage, label, &[], caps, true)?;
                let words = Cow::Owned(core::mem::take(&mut p.words));
                for &(t, s) in &p.sampled {
                    filtered.push((first_slot(op, t), first_slot(op, s)));
                }
                checked.push((stage, p));
                StageCode {
                    words,
                    specialize: false,
                }
            }
        };
        out.push(stage_code);
    }
    #[cfg(feature = "naga")]
    if let [(Stage::Vertex, v), (Stage::Fragment, f)] = checked.as_slice() {
        crate::shader::interface(label, v, f)?;
    }
    filtered.sort_unstable();
    filtered.dedup();
    Ok(Prepared {
        stages: out,
        needs,
        filtered,
    })
}

/// A program's bindings, counted by kind against the device's limits:
/// each of its stages sees them all (`Ash` makes them visible to every
/// stage), in its one descriptor set.
fn descriptors(op: &CreateProgram<'_>, limits: &crate::Limits) -> Result<(), GpuError> {
    let label = op.label;
    let mut n = crate::DescriptorLimits {
        samplers: 0,
        uniform_buffers: 0,
        storage_buffers: 0,
        sampled_images: 0,
        storage_images: 0,
    };
    let mut all = 0u64;
    for (i, kind) in op.bindings.iter().enumerate() {
        let count = op.counts.get(i).copied().unwrap_or(1);
        all += u64::from(count);
        let add = |x: &mut u32| *x = x.saturating_add(count);
        match kind {
            BindingKind::UniformBuffer => add(&mut n.uniform_buffers),
            BindingKind::StorageBuffer => add(&mut n.storage_buffers),
            BindingKind::SampledImage => {
                add(&mut n.samplers);
                add(&mut n.sampled_images);
            }
            BindingKind::Texture => add(&mut n.sampled_images),
            BindingKind::Sampler => add(&mut n.samplers),
            BindingKind::StorageImage => add(&mut n.storage_images),
        }
    }
    let (stage, set) = (limits.stage_descriptors, limits.set_descriptors);
    for (what, field, has, per_stage, per_set) in [
        (
            "samplers",
            "samplers",
            n.samplers,
            stage.samplers,
            set.samplers,
        ),
        (
            "uniform buffers",
            "uniform_buffers",
            n.uniform_buffers,
            stage.uniform_buffers,
            set.uniform_buffers,
        ),
        (
            "storage buffers",
            "storage_buffers",
            n.storage_buffers,
            stage.storage_buffers,
            set.storage_buffers,
        ),
        (
            "sampled images",
            "sampled_images",
            n.sampled_images,
            stage.sampled_images,
            set.sampled_images,
        ),
        (
            "storage images",
            "storage_images",
            n.storage_images,
            stage.storage_images,
            set.storage_images,
        ),
    ] {
        if has > per_stage {
            return Err(invalid(format!(
                "program `{label}` binds {has} {what}, and each of its stages sees them all: \
                 more than the device's {per_stage} a stage (Limits::stage_descriptors.{field})"
            )));
        }
        if has > per_set {
            return Err(invalid(format!(
                "program `{label}` binds {has} {what}, more than the device's {per_set} in a \
                 descriptor set (Limits::set_descriptors.{field})"
            )));
        }
    }
    // The fragment stage sees the colour targets too.
    if let ProgramKind::Draw(p) = op.kind {
        all += p.targets.iter().flatten().count() as u64;
    }
    if all > u64::from(limits.bindings_per_stage) {
        return Err(invalid(format!(
            "program `{label}` binds {all} resources (its colour targets counted), and each of \
             its stages sees them all: more than the device's {} a stage \
             (Limits::bindings_per_stage)",
            limits.bindings_per_stage
        )));
    }
    Ok(())
}

/// That a draw program's targets are of formats the device draws into
/// (`COLOR_ATTACHMENT`, and `COLOR_ATTACHMENT_BLEND` for one that
/// blends) and its depth of one it tests depth in
/// (`DEPTH_STENCIL_ATTACHMENT`): [`GpuError::Unsupported`] if not.
fn attachments(op: &CreateProgram<'_>, caps: &Caps) -> Result<(), GpuError> {
    let ProgramKind::Draw(p) = op.kind else {
        return Ok(());
    };
    let label = op.label;
    for (slot, t) in p.targets.iter().enumerate() {
        let Some(t) = t else { continue };
        if !caps.formats.has(t.format, Attachable::COLOR) {
            return Err(GpuError::Unsupported(format!(
                "program `{label}`: this device does not draw into {:?} (target {slot})",
                t.format
            )));
        }
        if t.blend != crate::Blend::Replace && !caps.formats.has(t.format, Attachable::BLEND) {
            return Err(GpuError::Unsupported(format!(
                "program `{label}`: this device does not blend into {:?} (target {slot}); \
                 use Blend::Replace",
                t.format
            )));
        }
    }
    if let Some(d) = p.depth
        && !caps.formats.has(d.format, Attachable::DEPTH)
    {
        return Err(GpuError::Unsupported(format!(
            "program `{label}`: this device does not test depth in {:?}",
            d.format
        )));
    }
    Ok(())
}

/// The checks of a program that are not of its code.
fn shape(op: &CreateProgram<'_>, limits: &crate::Limits) -> Result<(), GpuError> {
    let label = op.label;
    if !op.push_constants.is_multiple_of(4) || op.push_constants > 128 {
        return Err(invalid(format!(
            "program `{label}`: push constants must be a multiple of 4 bytes, at most 128"
        )));
    }
    if !op.counts.is_empty() && op.counts.len() != op.bindings.len() {
        return Err(invalid(format!(
            "program `{label}` has {} bindings and {} counts",
            op.bindings.len(),
            op.counts.len()
        )));
    }
    if let Some(i) = op.counts.iter().position(|&n| n == 0) {
        return Err(invalid(format!(
            "program `{label}`: binding {i} is an array of none"
        )));
    }
    for (i, c) in op.constants.iter().enumerate() {
        if op.constants[..i].iter().any(|d| d.id == c.id) {
            return Err(invalid(format!(
                "program `{label}`: constant {} is set twice",
                c.id
            )));
        }
    }
    let ProgramKind::Draw(p) = op.kind else {
        return Ok(());
    };
    let mut locations = Vec::new();
    for (slot, layout) in p.vertex_buffers.iter().enumerate() {
        let Some(layout) = layout else { continue };
        if layout.stride == 0 {
            return Err(invalid(format!(
                "program `{label}`: vertex buffer {slot} needs a stride"
            )));
        }
        if slot as u64 >= u64::from(limits.vertex_bindings) {
            return Err(invalid(format!(
                "program `{label}`: vertex buffer {slot} is past the device's {} \
                 (Limits::vertex_bindings)",
                limits.vertex_bindings
            )));
        }
        if layout.stride > limits.vertex_stride {
            return Err(invalid(format!(
                "program `{label}`: vertex buffer {slot}'s stride of {} bytes is more than the \
                 device's {} (Limits::vertex_stride)",
                layout.stride, limits.vertex_stride
            )));
        }
        for a in layout.attrs {
            if a.location >= limits.vertex_attributes {
                return Err(invalid(format!(
                    "program `{label}`: an attribute at location {}, and the device has \
                     locations 0 to {} (Limits::vertex_attributes)",
                    a.location,
                    limits.vertex_attributes.saturating_sub(1)
                )));
            }
            if a.offset > limits.vertex_attribute_offset {
                return Err(invalid(format!(
                    "program `{label}`: the attribute at location {} is {} bytes into the \
                     vertex, more than the device's {} (Limits::vertex_attribute_offset)",
                    a.location, a.offset, limits.vertex_attribute_offset
                )));
            }
            if u64::from(a.offset) + u64::from(a.format.size()) > u64::from(layout.stride) {
                return Err(invalid(format!(
                    "program `{label}`: the attribute at location {} runs past vertex buffer {slot}'s stride",
                    a.location
                )));
            }
            if locations.contains(&a.location) {
                return Err(invalid(format!(
                    "program `{label}`: two attributes at location {}",
                    a.location
                )));
            }
            locations.push(a.location);
        }
    }
    if p.targets.iter().all(Option::is_none) && p.depth.is_none() {
        return Err(invalid(format!(
            "program `{label}` draws into nothing: give it a colour target or depth"
        )));
    }
    for t in p.targets.iter().flatten() {
        if t.format.is_depth() || t.format.is_compressed() {
            return Err(invalid(format!(
                "program `{label}`: {:?} is not a colour target format",
                t.format
            )));
        }
        if t.format.is_integer() && t.blend != crate::Blend::Replace {
            return Err(invalid(format!(
                "program `{label}`: integer targets ({:?}) cannot blend",
                t.format
            )));
        }
    }
    if let Some(d) = p.depth {
        if !d.format.is_depth() {
            return Err(invalid(format!(
                "program `{label}`: {:?} is not a depth format",
                d.format
            )));
        }
        if d.stencil.is_some() && !d.format.has_stencil() {
            return Err(invalid(format!(
                "program `{label}`: a stencil test needs a format with stencil, not {:?}",
                d.format
            )));
        }
    }
    if !valid_samples(p.samples) {
        return Err(invalid(format!(
            "program `{label}`: samples are a power of two, at most 64, not {}",
            p.samples
        )));
    }
    if p.samples > limits.samples {
        return Err(invalid(format!(
            "program `{label}` draws {} samples per pixel, more than the device's {} \
             (Limits::samples)",
            p.samples, limits.samples
        )));
    }
    if p.raster.restart
        && !matches!(
            p.raster.topology,
            Topology::LineStrip | Topology::TriangleStrip | Topology::TriangleFan
        )
    {
        return Err(invalid(format!(
            "program `{label}`: primitive restart is for strips and fans"
        )));
    }
    Ok(())
}

pub(crate) fn upload(l: &impl Lookup, id: u64, offset: u64, len: u64) -> Result<(), GpuError> {
    let (size, _) = buffer(l, id)?;
    range("upload", offset, len, size)
}

pub(crate) fn download(l: &impl Lookup, id: u64, offset: u64, len: u64) -> Result<(), GpuError> {
    let (size, _) = buffer(l, id)?;
    range("download", offset, len, size)
}

/// An image that can be moved in or out.
fn movable(l: &impl Lookup, id: u64) -> Result<CreateImage, GpuError> {
    let op = image(l, id)?;
    if op.samples > 1 {
        return Err(invalid(
            "a multisampled image cannot be moved in or out: resolve it first",
        ));
    }
    if op.format.has_stencil() {
        return Err(invalid(format!(
            "{:?} images cannot be moved in or out (D16Unorm and D32Float can)",
            op.format
        )));
    }
    Ok(op)
}

/// A region within `op`: its level, layers and box inside it, and on whole
/// blocks of a compressed format (or reaching the level's edge).
fn region_in(op: &CreateImage, r: &crate::ImageRegion, what: &str) -> Result<(), GpuError> {
    if r.mip >= op.mips {
        return Err(invalid(format!(
            "{what}: the image has {} mip levels, not {}",
            op.mips,
            r.mip + 1
        )));
    }
    let (layers, extent) = r.resolve(op);
    if layers == 0 || u64::from(r.layer) + u64::from(layers) > u64::from(op.layers) {
        return Err(invalid(format!(
            "{what}: layers {}..{} are outside the image's {}",
            r.layer,
            u64::from(r.layer) + u64::from(layers),
            op.layers
        )));
    }
    let (w, h, d) = op.extent(r.mip);
    let size = [w, h, d];
    let (bw, bh, _) = op.format.block();
    let block = [bw, bh, 1];
    for axis in 0..3 {
        let (from, n) = (r.offset[axis], extent[axis]);
        if n == 0 || u64::from(from) + u64::from(n) > u64::from(size[axis]) {
            return Err(invalid(format!(
                "{what}: the box {:?} + {:?} is outside level {}'s {w}x{h}x{d}",
                r.offset, extent, r.mip
            )));
        }
        if !from.is_multiple_of(block[axis])
            || (!n.is_multiple_of(block[axis]) && from + n != size[axis])
        {
            return Err(invalid(format!(
                "{what}: a {:?} region is on whole {bw}x{bh} blocks",
                op.format
            )));
        }
    }
    Ok(())
}

/// An upload or download of `len` bytes to or from `region` of image `id`.
pub(crate) fn image_region(
    l: &impl Lookup,
    id: u64,
    region: &crate::ImageRegion,
    len: usize,
    what: &str,
) -> Result<CreateImage, GpuError> {
    let op = movable(l, id)?;
    region_in(&op, region, what)?;
    let want = region.bytes(&op);
    if len as u64 != want {
        return Err(invalid(format!(
            "{what}: the region is {want} bytes, the data {len}"
        )));
    }
    Ok(op)
}

pub(crate) fn copy_image(l: &impl Lookup, op: &crate::CopyImage) -> Result<(), GpuError> {
    if op.src == op.dst {
        return Err(invalid(
            "copy: from an image to itself (for its mip levels, GenerateMips)",
        ));
    }
    let (src, dst) = (movable(l, op.src.raw())?, movable(l, op.dst.raw())?);
    let same = src.format == dst.format
        || (!src.format.is_compressed()
            && !dst.format.is_compressed()
            && !src.format.is_depth()
            && !dst.format.is_depth()
            && src.format.bytes_per_pixel() == dst.format.bytes_per_pixel());
    if !same {
        return Err(invalid(format!(
            "copy: from {:?} to {:?}: copies keep the format (or its size per pixel)",
            src.format, dst.format
        )));
    }
    let region = |at: &crate::ImageAt| crate::ImageRegion {
        mip: at.mip,
        layer: at.layer,
        layers: op.layers,
        offset: at.offset,
        extent: op.extent,
    };
    region_in(&src, &region(&op.src_at), "copy from")?;
    region_in(&dst, &region(&op.dst_at), "copy to")
}

pub(crate) fn blit(l: &impl Lookup, op: &crate::BlitImage) -> Result<(), GpuError> {
    if op.src == op.dst {
        return Err(invalid(
            "blit: from an image to itself (for its mip levels, GenerateMips)",
        ));
    }
    let (src, dst) = (movable(l, op.src.raw())?, movable(l, op.dst.raw())?);
    for (img, what) in [(&src, "from"), (&dst, "to")] {
        if img.format.is_compressed() {
            return Err(invalid(format!(
                "blit {what}: {:?} images cannot be blitted",
                img.format
            )));
        }
    }
    // Signed and unsigned integers do not mix either.
    if src.format.is_integer() != dst.format.is_integer()
        || (src.format.is_integer() && Class::of(src.format) != Class::of(dst.format))
        || src.format.is_depth() != dst.format.is_depth()
        || (src.format.is_depth() && src.format != dst.format)
    {
        return Err(invalid(format!(
            "blit: from {:?} to {:?}: signed and unsigned integers, depth and colour do not mix",
            src.format, dst.format
        )));
    }
    if (src.format.is_integer() || src.format.is_depth()) && op.filter != crate::Filter::Nearest {
        return Err(invalid(format!(
            "blit: {:?} is blitted with Filter::Nearest",
            src.format
        )));
    }
    for (img, mip, layer, rect, what) in [
        (&src, op.src_mip, op.src_layer, op.src_rect, "from"),
        (&dst, op.dst_mip, op.dst_layer, op.dst_rect, "to"),
    ] {
        let [x0, y0, x1, y1] = rect;
        let r = crate::ImageRegion::level(mip).layers(layer, 1).rect(
            x0,
            y0,
            x1.saturating_sub(x0),
            y1.saturating_sub(y0),
        );
        region_in(img, &r, &format!("blit {what}"))?;
    }
    Ok(())
}

pub(crate) fn generate_mips(
    l: &impl Lookup,
    op: &crate::GenerateMips,
) -> Result<CreateImage, GpuError> {
    let img = movable(l, op.image.raw())?;
    if img.mips < 2 {
        return Err(invalid("generate mips: the image has one mip level"));
    }
    if img.format.is_compressed() || img.format.is_integer() || img.format.is_depth() {
        return Err(invalid(format!(
            "generate mips: {:?} does not filter",
            img.format
        )));
    }
    Ok(img)
}

pub(crate) fn fill(l: &impl Lookup, op: &crate::FillBuffer) -> Result<(), GpuError> {
    let (size, _) = buffer(l, op.buffer.raw())?;
    if !op.offset.is_multiple_of(4) || !op.size.is_multiple_of(4) {
        return Err(invalid("fill: the offset and size are multiples of 4"));
    }
    range("fill", op.offset, op.size, size)
}

pub(crate) fn copy(l: &impl Lookup, op: &CopyBuffer) -> Result<(), GpuError> {
    let (src_size, _) = buffer(l, op.src.raw())?;
    let (dst_size, _) = buffer(l, op.dst.raw())?;
    range("copy from", op.src_offset, op.size, src_size)?;
    range("copy to", op.dst_offset, op.size, dst_size)?;
    if op.src == op.dst {
        let (a, b) = (op.src_offset, op.dst_offset);
        if a < b + op.size && b < a + op.size {
            return Err(invalid("copy: the ranges overlap"));
        }
    }
    Ok(())
}

/// That `img`, sampled with `smp`, filters as the sampler does: a linear
/// filter needs a format (and tiling) the device filters linearly.
fn linear(
    l: &impl Lookup,
    label: &str,
    what: &str,
    img: crate::Image,
    smp: crate::Sampler,
) -> Result<(), GpuError> {
    let s = sampler(l, smp.raw())?;
    let format = image(l, img.raw())?.format;
    if (s.mag == crate::Filter::Linear || s.min == crate::Filter::Linear)
        && !l.filters_linearly(img.raw(), format)
    {
        return Err(invalid(format!(
            "program `{label}`: {what} is a {format:?} image, which this device does not \
             filter linearly, and its sampler filters with Filter::Linear (use \
             Filter::Nearest)"
        )));
    }
    Ok(())
}

/// Checks bindings against a program's layout, and each resource's usage.
fn bindings(
    l: &impl Lookup,
    p: &ProgramInfo<'_>,
    bound: &[Bind],
    push: &[u8],
) -> Result<(), GpuError> {
    if bound.len() != p.bindings.len() {
        return Err(invalid(format!(
            "program `{}` has {} bindings, {} were given",
            p.label,
            p.bindings.len(),
            bound.len()
        )));
    }
    let name = |i: usize| {
        let (b, e) = p.slots[i];
        if p.slots.iter().filter(|s| s.0 == b).count() > 1 {
            format!("binding {b}[{e}]")
        } else {
            format!("binding {b}")
        }
    };
    for (i, (b, want)) in bound.iter().zip(p.bindings).enumerate() {
        if b.kind() != *want {
            return Err(invalid(format!(
                "program `{}`: {} is a {want:?}, given a {:?}",
                p.label,
                name(i),
                b.kind()
            )));
        }
        let ok = match *b {
            Bind::Uniform(buf) => buffer(l, buf.raw())?.1.contains(BufferUsage::UNIFORM),
            Bind::Storage(buf) => buffer(l, buf.raw())?.1.contains(BufferUsage::STORAGE),
            Bind::Sampled(img, smp) => {
                sampler(l, smp.raw())?;
                image(l, img.raw())?.usage.contains(ImageUsage::SAMPLED)
            }
            Bind::Texture(img) => image(l, img.raw())?.usage.contains(ImageUsage::SAMPLED),
            Bind::Sampler(smp) => sampler(l, smp.raw()).is_ok(),
            Bind::StorageImage(img) => image(l, img.raw())?.usage.contains(ImageUsage::STORAGE),
        };
        if !ok {
            return Err(invalid(format!(
                "program `{}`: {}'s resource was not created for that use",
                p.label,
                name(i)
            )));
        }
        // A program is given the whole buffer: within the device's range.
        let ranged = match *b {
            Bind::Uniform(buf) => Some((buf, l.limits().uniform_buffer_range, "uniform")),
            Bind::Storage(buf) => Some((buf, l.limits().storage_buffer_range, "storage")),
            _ => None,
        };
        if let Some((buf, max, what)) = ranged {
            let (size, _) = buffer(l, buf.raw())?;
            if size > u64::from(max) {
                return Err(invalid(format!(
                    "program `{}`: {} is a {what} buffer of {size} bytes, more than the \
                     device's {max} (Limits::{what}_buffer_range)",
                    p.label,
                    name(i)
                )));
            }
        }
        if let Bind::Sampled(img, smp) = *b {
            linear(l, p.label, &name(i), img, smp)?;
        }
        // What a checked shader reads it as.
        match (p.needs.get(i).copied().unwrap_or(Need::Any), *b) {
            (Need::Buffer { min }, Bind::Uniform(buf) | Bind::Storage(buf)) => {
                let (size, _) = buffer(l, buf.raw())?;
                if size < min {
                    return Err(invalid(format!(
                        "program `{}`: the shader reads {} bytes of {}, a buffer of {size}",
                        p.label,
                        min,
                        name(i)
                    )));
                }
            }
            (
                Need::Image {
                    dim,
                    multi,
                    class,
                    storage,
                },
                Bind::Texture(img) | Bind::StorageImage(img) | Bind::Sampled(img, _),
            ) => {
                let op = image(l, img.raw())?;
                if !fits(&op, dim, multi, class, storage) {
                    return Err(invalid(format!(
                        "program `{}`: the shader reads {} as a {dim:?} image{} of {class:?}{}, \
                         and it is a {:?} image of {} layers, {} samples, {:?}",
                        p.label,
                        name(i),
                        if multi { ", multisampled," } else { "" },
                        storage.map_or_else(String::new, |f| format!(" in {f:?}")),
                        op.kind,
                        op.layers,
                        op.samples,
                        op.format
                    )));
                }
            }
            _ => {}
        }
    }
    // Each texture, with each sampler it may be sampled with.
    for &(t, s) in p.filtered {
        if let (Some(Bind::Texture(img)), Some(Bind::Sampler(smp))) = (bound.get(t), bound.get(s)) {
            linear(
                l,
                p.label,
                &format!("{}, sampled with {},", name(t), name(s)),
                *img,
                *smp,
            )?;
        }
    }
    if push.len() as u32 != p.push_constants {
        return Err(invalid(format!(
            "program `{}` takes {} bytes of push constants, {} were given",
            p.label,
            p.push_constants,
            push.len()
        )));
    }
    Ok(())
}

/// Indirect counts: `len` bytes at `offset` of `id`.
fn indirect(l: &impl Lookup, what: &str, id: u64, offset: u64, len: u64) -> Result<(), GpuError> {
    let (size, usage) = buffer(l, id)?;
    if !usage.contains(BufferUsage::INDIRECT) {
        return Err(invalid(format!(
            "{what}: the counts' buffer was not created for indirect counts"
        )));
    }
    if !offset.is_multiple_of(4) {
        return Err(invalid(format!(
            "{what}: the counts are at a multiple of 4 bytes"
        )));
    }
    range(what, offset, len, size)
}

pub(crate) fn dispatch_indirect(
    l: &impl Lookup,
    op: &crate::DispatchIndirect<'_>,
) -> Result<(), GpuError> {
    let p = program(l, op.program.raw())?;
    if !p.compute {
        return Err(invalid(format!(
            "program `{}` is not a compute program",
            p.label
        )));
    }
    indirect(l, "dispatch", op.buffer.raw(), op.offset, 12)?;
    bindings(l, &p, op.bindings, op.push)
}

pub(crate) fn dispatch(l: &impl Lookup, op: &Dispatch<'_>) -> Result<(), GpuError> {
    let p = program(l, op.program.raw())?;
    if !p.compute {
        return Err(invalid(format!(
            "program `{}` is not a compute program",
            p.label
        )));
    }
    groups(l, "dispatch", op.groups)?;
    bindings(l, &p, op.bindings, op.push)
}

/// One image a draw writes, checked against what the program draws.
fn attachment(
    l: &impl Lookup,
    label: &str,
    what: &str,
    (id, mip, layer): (u64, u32, u32),
    format: Format,
    samples: u32,
) -> Result<CreateImage, GpuError> {
    let img = image(l, id)?;
    if !img.usage.contains(ImageUsage::TARGET) {
        return Err(invalid(format!("draw: {what} was not created as a target")));
    }
    if img.format != format {
        return Err(invalid(format!(
            "draw: program `{label}` draws {format:?} into {what}, which is {:?}",
            img.format
        )));
    }
    if img.samples != samples {
        return Err(invalid(format!(
            "draw: program `{label}` draws {samples} samples per pixel, {what} has {}",
            img.samples
        )));
    }
    let layers = if img.kind == ImageKind::D3 {
        img.extent(mip).2
    } else {
        img.layers
    };
    if mip >= img.mips || layer >= layers {
        return Err(invalid(format!(
            "draw: {what} has no mip level {mip}, layer {layer}"
        )));
    }
    Ok(img)
}

pub(crate) fn draw(l: &impl Lookup, op: &Draw<'_>) -> Result<(), GpuError> {
    let p = program(l, op.program.raw())?;
    let Some(info) = p.draw else {
        return Err(invalid(format!(
            "program `{}` is not a draw program",
            p.label
        )));
    };
    let label = p.label;
    let mut size: Option<(u32, u32)> = None;
    let mut same_size = |what: &str, img: &CreateImage, mip: u32| -> Result<(), GpuError> {
        let (w, h, _) = img.extent(mip);
        match size {
            None => {
                size = Some((w, h));
                Ok(())
            }
            Some(s) if s == (w, h) => Ok(()),
            Some((sw, sh)) => Err(invalid(format!(
                "draw: {what} is {w}x{h}, the other targets {sw}x{sh}"
            ))),
        }
    };
    let mut written = Vec::new();
    for (slot, (want, got)) in info.targets.iter().zip(&op.targets).enumerate() {
        let what = format!("target {slot}");
        match (want, got) {
            (None, None) => {}
            (None, Some(_)) => {
                return Err(invalid(format!(
                    "draw: program `{label}` has no target {slot}"
                )));
            }
            (Some(_), None) => {
                return Err(invalid(format!(
                    "draw: program `{label}` draws into target {slot}, none was given"
                )));
            }
            (Some(format), Some(a)) => {
                let img = attachment(
                    l,
                    label,
                    &what,
                    (a.image.raw(), a.mip, a.layer),
                    *format,
                    info.samples,
                )?;
                same_size(&what, &img, a.mip)?;
                written.push(a.image.raw());
                if let Some(r) = a.resolve {
                    if info.samples == 1 {
                        return Err(invalid(format!(
                            "draw: {what} is not multisampled, so has nothing to resolve"
                        )));
                    }
                    if format.is_integer() {
                        return Err(invalid(format!(
                            "draw: {what} holds integers, which do not resolve"
                        )));
                    }
                    let into = image(l, r.raw())?;
                    if into.samples != 1
                        || into.format != *format
                        || into.extent(0).0 != img.extent(a.mip).0
                        || into.extent(0).1 != img.extent(a.mip).1
                    {
                        return Err(invalid(format!(
                            "draw: {what} resolves into an image of its format and size, with one sample"
                        )));
                    }
                    if !into.usage.contains(ImageUsage::TARGET) {
                        return Err(invalid(format!(
                            "draw: {what}'s resolve image was not created as a target"
                        )));
                    }
                    written.push(r.raw());
                }
            }
        }
    }
    match (info.depth, op.depth) {
        (None, None) => {}
        (None, Some(_)) => {
            return Err(invalid(format!(
                "draw: program `{label}` does not test depth, a depth image was given"
            )));
        }
        (Some(_), None) => {
            return Err(invalid(format!(
                "draw: program `{label}` tests depth, no depth image was given"
            )));
        }
        (Some(format), Some(d)) => {
            let img = attachment(
                l,
                label,
                "the depth image",
                (d.image.raw(), d.mip, d.layer),
                format,
                info.samples,
            )?;
            same_size("the depth image", &img, d.mip)?;
            written.push(d.image.raw());
            if let DepthLoad::Clear { depth, .. } = d.load
                && !(0.0..=1.0).contains(&depth)
            {
                return Err(invalid("draw: depth clears to a value in [0, 1]"));
            }
        }
    }
    for i in 0..written.len() {
        if written[..i].contains(&written[i]) {
            return Err(invalid("draw: an image is written twice"));
        }
    }
    for b in op.bindings {
        let id = match *b {
            Bind::Sampled(i, _) | Bind::Texture(i) | Bind::StorageImage(i) => i.raw(),
            Bind::Uniform(_) | Bind::Storage(_) | Bind::Sampler(_) => continue,
        };
        if written.contains(&id) {
            return Err(invalid("draw: an image it draws into is bound to it too"));
        }
    }
    // An indirect draw's counts are unknown here: what they read is
    // unchecked.
    let (vertices, instances) = match op.indirect {
        Some(_) => (0, 0),
        None => (u64::from(op.vertex_count), u64::from(op.instance_count)),
    };
    if let Some(q) = op.occlusion {
        query_slot(l, "draw", (q.0.raw(), q.1), crate::QueryKind::Occlusion)?;
    }
    if let Some(ind) = op.indirect {
        let size = crate::Indirect::command_size(op.index.is_some());
        let step = ind.step(op.index.is_some());
        if step < size || !step.is_multiple_of(4) {
            return Err(invalid(format!(
                "draw: indirect commands are {size} bytes, {step} apart: a multiple of 4, at least that"
            )));
        }
        let len = match ind.count {
            0 => 0,
            n => u64::from(n - 1) * u64::from(step) + u64::from(size),
        };
        indirect(l, "draw", ind.buffer.raw(), ind.offset, len)?;
    }
    for (slot, (want, got)) in info
        .vertex_buffers
        .iter()
        .zip(&op.vertex_buffers)
        .enumerate()
    {
        match (want, got) {
            (None, None) => {}
            (None, Some(_)) => {
                return Err(invalid(format!(
                    "draw: program `{label}` reads no vertex buffer {slot}"
                )));
            }
            (Some(_), None) => {
                return Err(invalid(format!(
                    "draw: program `{label}` reads vertex buffer {slot}, none was given"
                )));
            }
            (Some((stride, step)), Some(v)) => {
                let (size, usage) = buffer(l, v.buffer.raw())?;
                if !usage.contains(BufferUsage::VERTEX) {
                    return Err(invalid(format!(
                        "draw: vertex buffer {slot} was not created for vertices"
                    )));
                }
                // Binding it at or past its end is undefined, robust
                // access or not.
                if v.offset >= size {
                    return Err(invalid(format!(
                        "draw: vertex buffer {slot} is bound at byte {}, and it has {size}: bind it within",
                        v.offset
                    )));
                }
                // Vertices past its end are defined (`Ash` turns
                // `robustBufferAccess` on: bytes of the vertex buffers,
                // zeros or `(0, 0, 0, x)` vectors): what an index or an
                // indirect command reaches is not checked.
                let elements = match step {
                    Step::Vertex if op.index.is_some() => 0,
                    Step::Vertex => u64::from(op.first) + vertices,
                    Step::Instance => u64::from(op.first_instance) + instances,
                };
                let needed = v.offset + u64::from(*stride) * elements;
                if (vertices > 0 && instances > 0) && needed > size {
                    return Err(invalid(format!(
                        "draw: vertex buffer {slot} needs {needed} bytes, it has {size}"
                    )));
                }
            }
        }
    }
    if let Some(index) = op.index {
        let (size, usage) = buffer(l, index.buffer.raw())?;
        if !usage.contains(BufferUsage::INDEX) {
            return Err(invalid(
                "draw: the index buffer was not created for indices",
            ));
        }
        if !index.offset.is_multiple_of(index.format.size()) {
            return Err(invalid(
                "draw: the index buffer's offset is not a multiple of the index size",
            ));
        }
        if index.offset >= size {
            return Err(invalid(format!(
                "draw: the index buffer is bound at byte {}, and it has {size}: bind it within",
                index.offset
            )));
        }
        // A direct draw's indices are within the buffer. An indirect
        // draw's are the GPU's to choose: `Ash` draws one only with
        // `robustBufferAccess2`, which defines a read past the buffer.
        let needed = index.offset + index.format.size() * (u64::from(op.first) + vertices);
        if op.indirect.is_none() && needed > size {
            return Err(invalid(format!(
                "draw: {} indices need {needed} bytes, the buffer has {size}",
                op.vertex_count
            )));
        }
    } else if op.base_vertex != 0 {
        return Err(invalid("draw: a base vertex is for indexed draws"));
    }
    if let Some(v) = op.viewport {
        viewport(l.limits(), &v)?;
    }
    if let Some(s) = op.scissor {
        if s.x < 0 || s.y < 0 {
            return Err(invalid("draw: a scissor starts at x, y of 0 or more"));
        }
        // Vulkan's offsets are `i32`s: the far edge must be one too.
        let max = i64::from(i32::MAX);
        if i64::from(s.x) + i64::from(s.width) > max || i64::from(s.y) + i64::from(s.height) > max
        {
            return Err(invalid(format!(
                "draw: a scissor's far edge, x + width and y + height, is at most {max}"
            )));
        }
    }
    bindings(l, &p, op.bindings, op.push)
}

/// That a viewport is one the device takes: finite, a positive width and
/// a height (negative flips it) within [`Limits::viewport`], and every
/// edge within [`Limits::viewport_bounds`]; depths in [0, 1].
///
/// [`Limits::viewport`]: crate::Limits::viewport
/// [`Limits::viewport_bounds`]: crate::Limits::viewport_bounds
fn viewport(limits: &crate::Limits, v: &crate::Viewport) -> Result<(), GpuError> {
    let all = [v.x, v.y, v.width, v.height, v.min_depth, v.max_depth];
    if !all.iter().all(|f| f.is_finite()) {
        return Err(invalid(format!(
            "draw: a viewport's numbers are finite, not {v:?}"
        )));
    }
    if !(0.0..=1.0).contains(&v.min_depth) || !(0.0..=1.0).contains(&v.max_depth) {
        return Err(invalid("draw: a viewport's depths are in [0, 1]"));
    }
    let [mw, mh] = limits.viewport;
    if v.width <= 0.0 || v.width > mw as f32 {
        return Err(invalid(format!(
            "draw: a viewport's width is more than 0 and at most the device's {mw} \
             (Limits::viewport), not {}",
            v.width
        )));
    }
    if v.height == 0.0 || v.height.abs() > mh as f32 {
        return Err(invalid(format!(
            "draw: a viewport's height is not 0, and at most the device's {mh} either way \
             (Limits::viewport), not {}",
            v.height
        )));
    }
    let [lo, hi] = limits.viewport_bounds.map(|b| b as f64);
    let (x, y) = (f64::from(v.x), f64::from(v.y));
    let edges = [x, x + f64::from(v.width), y, y + f64::from(v.height)];
    if edges.iter().any(|&e| e < lo || e > hi) {
        return Err(invalid(format!(
            "draw: a viewport's edges are within the device's [{lo}, {hi}] \
             (Limits::viewport_bounds): x {x}..{}, y {y}..{}",
            edges[1], edges[3]
        )));
    }
    Ok(())
}

/// A dmabuf to import: a format this crate reads, one plane, and rows at
/// least an image's width apart, a whole number of pixels.
#[cfg(drm)]
pub(crate) fn dmabuf(buf: &crate::drm::Dmabuf, usage: ImageUsage) -> Result<(), GpuError> {
    let Some((format, _)) = buf.format.format() else {
        return Err(GpuError::Unsupported(format!(
            "dmabufs in {:?}; see Fourcc::SUPPORTED",
            buf.format
        )));
    };
    create_image(&CreateImage::new(buf.width, buf.height, format, usage))?;
    let [plane] = buf.planes.as_slice() else {
        return Err(GpuError::Invalid(format!(
            "a {:?} dmabuf has one plane, not {}",
            buf.format,
            buf.planes.len()
        )));
    };
    let bpp = format.bytes_per_pixel();
    if u64::from(plane.stride) < u64::from(buf.width) * u64::from(bpp) {
        return Err(GpuError::Invalid(format!(
            "a dmabuf's stride of {} is shorter than a row of {} pixels",
            plane.stride, buf.width
        )));
    }
    if !plane.stride.is_multiple_of(bpp) {
        return Err(GpuError::Invalid(format!(
            "a dmabuf's stride of {} is not a whole number of {bpp}-byte pixels",
            plane.stride
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A header, `OpCapability VulkanMemoryModel` (or the device scope),
    /// and `OpEntryPoint GLCompute %1 "main"`: what seam reads of a
    /// rust-gpu module.
    fn declaring(capability: u32) -> [u32; 12] {
        [
            MAGIC,
            0x0001_0500,
            0,
            10,
            0,
            (2 << 16) | spv::CAPABILITY,
            capability,
            (5 << 16) | spv::ENTRY_POINT,
            Stage::Compute.model(),
            1,
            u32::from_le_bytes(*b"main"),
            0,
        ]
    }

    #[test]
    fn the_memory_model_needs_the_feature() {
        let without = Caps {
            features: crate::GpuFeatures::default(),
            ..Caps::SIM
        };
        for (capability, flag) in [
            (spv::VULKAN_MEMORY_MODEL, "MEMORY_MODEL"),
            (
                spv::VULKAN_MEMORY_MODEL_DEVICE_SCOPE,
                "MEMORY_MODEL_DEVICE_SCOPE",
            ),
        ] {
            let words = declaring(capability);
            match code(&words, "main", Stage::Compute, "p", &[], &without, false) {
                Err(GpuError::Unsupported(why)) => {
                    assert!(why.contains(&format!("GpuFeatures::{flag})")), "{why}");
                }
                other => panic!("not refused: {other:?}"),
            }
            code(&words, "main", Stage::Compute, "p", &[], &Caps::SIM, false)
                .expect("a device with the memory model takes it");
        }
    }

    #[test]
    fn the_least_device_draws_into_what_the_specification_requires() {
        let m = Attachable::MINIMUM;
        assert!(m.has(Format::Rgba8Unorm, Attachable::COLOR | Attachable::BLEND));
        assert!(m.has(Format::R32Float, Attachable::COLOR));
        assert!(!m.has(Format::R32Float, Attachable::BLEND));
        assert!(!m.has(Format::Rgba8Snorm, Attachable::COLOR));
        assert!(m.has(Format::D16Unorm, Attachable::DEPTH));
        assert!(!m.has(Format::D24UnormS8Uint, Attachable::DEPTH));
        assert!(!m.has(Format::Bc7Unorm, Attachable::COLOR));
    }
}
