//! A compute shader written in Rust (rust-gpu), run on the GPU through
//! `seam::ash` and, in the tests, in `SimGpu` as the plain Rust function it
//! also is.
//!
//! The shader is `double` in `crates/seam-ash/shaders`, compiled to
//! `shaders.spv` by that crate's `build` directory. The program runs it on
//! Vulkan where there is a device, and in the simulation otherwise. Both
//! get the same SPIR-V: `SimGpu` never runs it (its emulator, chosen by
//! the program's label, does the work), but checks it as `Ash` does, so
//! it must be a real module with the `double` entry point.
//!
//! naga, which checks WGSL and SPIR-V for `seam::ash::Shader` (the safe
//! way to make a program), does not read rust-gpu's modules, so this one
//! is given with the unsafe `Spirv::new_unchecked`: its `SAFETY` comments
//! say why it holds. rust-gpu's modules declare the Vulkan memory model,
//! so it runs only on a device that has it.
//!
//! The code needs `seam`'s feature `ash` alone (`seam::ash` includes
//! `SimGpu`); the example's required features add `std` and `test`.
//!
//! ```text
//! cargo run -p seam-rs --example gpu_double --features std,test,ash
//! ```

use seam::ash::*;
use seam::prelude::*;
use seam_ash_shaders as shaders;
use shaders::spirv_std::glam::UVec3;

/// The shader's SPIR-V, as rust-gpu wrote it.
fn words() -> Vec<u32> {
    bytes_u32(include_bytes!("../../seam-ash/shaders/shaders.spv"))
}

/// The core: doubles `numbers` on the GPU.
fn double<G>(gpu: &mut G, spirv: Spirv<'_>, numbers: &[u32]) -> Result<Vec<u32>, GpuError>
where
    G: Provide<CreateBuffer>
        + for<'a> Provide<CreateProgram<'a>>
        + for<'a> Perform<Upload<'a>>
        + for<'a> Perform<Dispatch<'a>>
        + for<'a> Perform<Download<'a>>,
{
    let program = CreateProgram::compute("double", spirv, "double", &[BindingKind::StorageBuffer]);
    gpu.acquire(program, |gpu, program| {
        let bytes = u32_bytes(numbers);
        gpu.acquire(
            CreateBuffer::new(bytes.len() as u64, BufferUsage::STORAGE),
            |gpu, buf| {
                gpu.perform(Upload::new(*buf, &bytes))?;
                let groups = (numbers.len() as u32).div_ceil(shaders::THREADS);
                gpu.perform(Dispatch::new(
                    *program,
                    &[Bind::Storage(*buf)],
                    [groups, 1, 1],
                ))?;
                let mut out = vec![0; bytes.len()];
                gpu.perform(Download::new(*buf, &mut out))?;
                Ok(bytes_u32(&out))
            },
        )
    })
}

/// A simulated GPU that runs `double` by calling the shader itself, one
/// invocation at a time.
fn simulated() -> SimGpu {
    let mut gpu = SimGpu::new();
    gpu.emulate("double", |run| {
        let mut numbers = bytes_u32(run.buffer(0));
        for x in 0..run.groups()[0] * shaders::THREADS {
            shaders::double(UVec3::new(x, 0, 0), &mut numbers);
        }
        run.buffer(0).copy_from_slice(&u32_bytes(&numbers));
    });
    gpu
}

/// What the shader needs of a device, past what rust-gpu's `spirv-val`
/// run made sure of (that it is valid SPIR-V): the Vulkan memory model it
/// declares, and that its resources and workgroup size fit the program.
///
/// # Safety
///
/// `words` are [`words`], and `gpu` runs them only if it has the Vulkan
/// memory model, or runs no code (`SimGpu`).
#[allow(unsafe_code)]
unsafe fn shader(words: &[u32]) -> Spirv<'_> {
    // SAFETY: rust-gpu's output, which `spirv-builder` runs `spirv-val`
    // on: valid SPIR-V for Vulkan, needing `Shader` and the Vulkan memory
    // model, which the caller promises the device has. Its one resource
    // is a storage buffer at set 0, binding 0, as `double` declares it,
    // read and written within its length; its workgroups are 64
    // invocations, within every device's limits.
    unsafe { Spirv::new_unchecked(words) }
}

/// The edge: Vulkan if there is a device with what the shader needs, the
/// simulation if not.
fn main() -> Result<(), GpuError> {
    let numbers: Vec<u32> = (1..=10).collect();
    let words = words();
    let doubled = match Ash::new() {
        Ok(mut gpu)
            if gpu
                .inspect(DeviceInfo)
                .features
                .contains(GpuFeatures::MEMORY_MODEL) =>
        {
            println!("on {}", gpu.inspect(DeviceInfo).name);
            // SAFETY: the device has the Vulkan memory model.
            #[allow(unsafe_code)]
            let spirv = unsafe { shader(&words) };
            double(&mut gpu, spirv, &numbers)?
        }
        found => {
            match found {
                Ok(_) => println!("this device lacks the Vulkan memory model; in the simulation"),
                Err(e) => println!("no Vulkan device ({e}); in the simulation"),
            }
            // SAFETY: the simulation runs no code.
            #[allow(unsafe_code)]
            let spirv = unsafe { shader(&words) };
            double(&mut simulated(), spirv, &numbers)?
        }
    };
    println!("{numbers:?}\n-> {doubled:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The core, and the shader's own code, in the simulation: no GPU.
    #[test]
    fn the_shader_doubles_in_the_simulation() {
        let numbers: Vec<u32> = (0..200).collect();
        let words = words();
        // SAFETY: the simulation runs no code.
        #[allow(unsafe_code)]
        let spirv = unsafe { shader(&words) };
        let doubled = double(&mut simulated(), spirv, &numbers).unwrap();
        assert_eq!(doubled, numbers.iter().map(|n| n * 2).collect::<Vec<_>>());
    }
}
