//! Importing dmabufs. Real ones come from a GPU driver; these hold linear
//! pixels in a memfd, made a real dmabuf through the kernel's udmabuf
//! where `/dev/udmabuf` can be opened. A GPU driver imports only a real
//! one (a memfd is refused, "could not map fd to handle"); llvmpipe takes
//! a bare memfd too, so that is the fallback. `SimGpu` reads either. One
//! core runs on both.
#![cfg(target_os = "linux")]

use std::os::fd::OwnedFd;

use seam_ash::drm::{Dmabuf, Fourcc, Modifier, Plane};
use seam_ash::*;
use seam_core::prelude::*;

/// A dmabuf: `rows` written `stride` bytes apart, after `offset`.
fn memfd_dmabuf(width: u32, format: Fourcc, rows: &[&[u8]], offset: u32, stride: u32) -> Dmabuf {
    use rustix::fs::{MemfdFlags, SealFlags};
    use std::io::Write;
    let fd = rustix::fs::memfd_create("dmabuf", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)
        .unwrap();
    let mut file = std::fs::File::from(fd);
    let mut bytes = vec![0xee; offset as usize + stride as usize * rows.len()];
    for (y, row) in rows.iter().enumerate() {
        let at = offset as usize + y * stride as usize;
        bytes[at..at + row.len()].copy_from_slice(row);
    }
    file.write_all(&bytes).unwrap();
    // udmabuf takes whole pages, and a memfd that cannot shrink.
    let page = rustix::param::page_size() as u64;
    let size = (bytes.len() as u64).div_ceil(page) * page;
    file.set_len(size).unwrap();
    rustix::fs::fcntl_add_seals(&file, SealFlags::SHRINK).unwrap();
    let fd = OwnedFd::from(file);
    Dmabuf {
        width,
        height: rows.len() as u32,
        format,
        modifier: Modifier::LINEAR,
        planes: vec![Plane { fd, offset, stride }],
    }
}

/// `buf` with its memfd made a real dmabuf, which a GPU driver imports, its
/// CPU writes flushed for the device; `buf` as it was where `/dev/udmabuf`
/// cannot be opened (llvmpipe imports a memfd). `SimGpu` reads only the
/// memfd: a real dmabuf is mapped, not read.
#[cfg(feature = "ash")]
fn real(mut buf: Dmabuf) -> Dmabuf {
    let size = std::fs::File::from(buf.planes[0].fd.try_clone().unwrap())
        .metadata()
        .unwrap()
        .len();
    if let Some(dmabuf) = udmabuf(&buf.planes[0].fd, size) {
        flush_for_device(&dmabuf);
        buf.planes[0].fd = dmabuf;
    }
    buf
}

/// Whether `result` is a driver refusing a memfd that could not be made a
/// real dmabuf (no udmabuf in this kernel): the device test cannot run
/// here, and says so.
#[cfg(feature = "ash")]
fn refused_memfd<T>(result: &Result<T, GpuError>) -> bool {
    /// `VK_ERROR_INVALID_EXTERNAL_HANDLE`.
    const INVALID_EXTERNAL_HANDLE: i32 = -1_000_072_003;
    let refused = matches!(result, Err(GpuError::Vulkan(INVALID_EXTERNAL_HANDLE)))
        && std::fs::metadata("/dev/udmabuf").is_err();
    if refused {
        eprintln!(
            "skipping: this driver imports only real dmabufs, and with no \
             /dev/udmabuf (CONFIG_UDMABUF) the test cannot make one"
        );
    }
    refused
}

/// Ends a CPU write to a dmabuf, as `DMA_BUF_IOCTL_SYNC` does, so a device
/// reading it past the CPU's caches sees what was written.
#[cfg(feature = "ash")]
fn flush_for_device(dmabuf: &OwnedFd) {
    /// `struct dma_buf_sync` (linux/dma-buf.h).
    #[repr(C)]
    struct Sync {
        flags: u64,
    }
    const WRITE: u64 = 2;
    const END: u64 = 4;
    const SYNC: rustix::ioctl::Opcode = rustix::ioctl::opcode::write::<Sync>(b'b', 0);
    for flags in [WRITE, END | WRITE] {
        // SAFETY: DMA_BUF_IOCTL_SYNC with its argument, on a dmabuf.
        #[allow(unsafe_code)]
        unsafe {
            rustix::ioctl::ioctl(
                dmabuf,
                rustix::ioctl::Setter::<SYNC, Sync>::new(Sync { flags }),
            )
        }
        .expect("syncing the dmabuf");
    }
}

/// A real dmabuf of the first `size` bytes of `memfd`, or `None` where
/// `/dev/udmabuf` cannot be opened.
#[cfg(feature = "ash")]
fn udmabuf(memfd: &OwnedFd, size: u64) -> Option<OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd};

    /// `struct udmabuf_create` (linux/udmabuf.h).
    #[repr(C)]
    struct Create {
        memfd: u32,
        flags: u32,
        offset: u64,
        size: u64,
    }
    const FLAGS_CLOEXEC: u32 = 0x01;

    /// `UDMABUF_CREATE`, `_IOW('u', 0x42, struct udmabuf_create)`, whose
    /// result is the new dmabuf's fd.
    struct CreateIoctl(Create);
    // SAFETY: the opcode, argument layout and result are udmabuf's.
    #[allow(unsafe_code)]
    unsafe impl rustix::ioctl::Ioctl for CreateIoctl {
        type Output = i32;
        const IS_MUTATING: bool = false;
        fn opcode(&self) -> rustix::ioctl::Opcode {
            rustix::ioctl::opcode::write::<Create>(b'u', 0x42)
        }
        fn as_ptr(&mut self) -> *mut core::ffi::c_void {
            (&raw mut self.0).cast()
        }
        unsafe fn output_from_ptr(
            out: rustix::ioctl::IoctlOutput,
            _: *mut core::ffi::c_void,
        ) -> rustix::io::Result<i32> {
            Ok(out)
        }
    }

    let dev = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/udmabuf")
        .ok()?;
    let create = CreateIoctl(Create {
        memfd: memfd.as_raw_fd() as u32,
        flags: FLAGS_CLOEXEC,
        offset: 0,
        size,
    });
    // SAFETY: `create` is a valid UDMABUF_CREATE request on an open
    // udmabuf device, and the fd it returns is new and ours.
    #[allow(unsafe_code)]
    let fd = unsafe { rustix::ioctl::ioctl(&dev, create) }.ok()?;
    #[allow(unsafe_code)]
    Some(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The core: imports a client's buffer and reads it back.
fn read_back<G>(gpu: &mut G, buf: &Dmabuf) -> Result<Vec<u8>, GpuError>
where
    G: for<'a> Provide<Import<&'a Dmabuf>> + for<'a> Perform<DownloadImage<'a>>,
{
    gpu.acquire(Import::new(buf), |gpu, image| {
        let mut out = vec![0; (buf.width * buf.height * 4) as usize];
        gpu.perform(DownloadImage::new(*image, &mut out))?;
        Ok(out)
    })
}

/// Two rows of two pixels, padded to 12-byte rows, after 4 bytes.
fn client_buffer() -> Dmabuf {
    memfd_dmabuf(
        2,
        Fourcc::ARGB8888,
        &[&[1, 2, 3, 4, 5, 6, 7, 8], &[9, 10, 11, 12, 13, 14, 15, 16]],
        4,
        12,
    )
}

/// The same pixels laid out as producers lay them out: at the start, in
/// 64-byte rows. A GPU driver may need that much: Honeykrisp (Asahi's
/// Vulkan) ignores a plane's offset, and reads zeros where rows are not a
/// multiple of 16 bytes, rather than refusing the layout.
#[cfg(feature = "ash")]
fn device_buffer() -> Dmabuf {
    memfd_dmabuf(
        2,
        Fourcc::ARGB8888,
        &[&[1, 2, 3, 4, 5, 6, 7, 8], &[9, 10, 11, 12, 13, 14, 15, 16]],
        0,
        64,
    )
}

const PIXELS: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];

#[test]
fn the_simulated_gpu_reads_a_dmabuf() {
    let mut sim = SimGpu::new();
    assert_eq!(read_back(&mut sim, &client_buffer()).unwrap(), PIXELS);
    assert!(sim.log().iter().any(|r| matches!(r, Recorded::Import(_))));
    assert_eq!(sim.live(), 0);
    // An unused alpha reads as opaque.
    let opaque = memfd_dmabuf(1, Fourcc::XRGB8888, &[&[1, 2, 3, 0]], 0, 4);
    assert_eq!(read_back(&mut sim, &opaque).unwrap(), [1, 2, 3, 255]);
}

#[test]
fn mistakes_in_a_dmabuf_are_caught() {
    let mut sim = SimGpu::new();
    let mut short = client_buffer();
    short.planes[0].stride = 4;
    assert!(
        matches!(read_back(&mut sim, &short), Err(GpuError::Invalid(why)) if why.contains("stride"))
    );
    let mut odd = client_buffer();
    odd.format = Fourcc::from_chars(*b"NV12");
    assert!(matches!(
        read_back(&mut sim, &odd),
        Err(GpuError::Unsupported(_))
    ));
    let mut tiled = client_buffer();
    tiled.modifier = Modifier(0x0100_0000_0000_0001);
    assert!(matches!(
        read_back(&mut sim, &tiled),
        Err(GpuError::Unsupported(_))
    ));
}

#[cfg(feature = "ash")]
mod vulkan {
    use super::*;
    use seam_ash::drm::DmabufFormats;

    fn gpu() -> Option<Ash> {
        Ash::with(&AshOptions {
            validation: true,
            ..AshOptions::default()
        })
        .map_err(|e| eprintln!("skipping: no Vulkan device with validation here ({e})"))
        .ok()
    }

    fn clean(gpu: &Ash) {
        let messages = gpu.validation_messages();
        assert!(
            messages.is_empty(),
            "validation reported:\n{}",
            messages.join("\n\n")
        );
    }

    /// Skips where the device imports no dmabufs.
    fn imports(gpu: &Ash) -> bool {
        let formats = gpu.inspect(DmabufFormats).unwrap();
        if formats.is_empty() {
            eprintln!("skipping: this device imports no dmabufs");
        }
        !formats.is_empty()
    }

    #[test]
    fn a_dmabuf_on_vulkan_reads_as_on_the_simulation() {
        let Some(mut gpu) = gpu() else { return };
        if !imports(&gpu) {
            return;
        }
        let formats = gpu.inspect(DmabufFormats).unwrap();
        assert!(
            formats
                .iter()
                .any(|f| f.fourcc == Fourcc::ARGB8888 && f.modifier == Modifier::LINEAR)
        );
        let buf = real(device_buffer());
        let read = read_back(&mut gpu, &buf);
        if refused_memfd(&read) {
            return;
        }
        assert_eq!(read.unwrap(), PIXELS);
        assert_eq!(
            read_back(&mut SimGpu::new(), &client_buffer()).unwrap(),
            PIXELS
        );
        // Imported again, after the client changed it.
        let changed = real(memfd_dmabuf(
            2,
            Fourcc::ARGB8888,
            &[&[9; 8], &[7; 8]],
            0,
            64,
        ));
        let mut want = [9; 16];
        want[8..].fill(7);
        assert_eq!(read_back(&mut gpu, &changed).unwrap(), want);
        assert_eq!(gpu.pending_counts(), (0, 0));
        clean(&gpu);
    }

    #[test]
    fn unimportable_layouts_say_so() {
        let Some(mut gpu) = gpu() else { return };
        if !imports(&gpu) {
            return;
        }
        let mut tiled = client_buffer();
        tiled.modifier = Modifier(0x0100_0000_0000_0001);
        let supported = gpu
            .inspect(DmabufFormats)
            .unwrap()
            .iter()
            .any(|f| f.modifier == tiled.modifier);
        if !supported {
            assert!(matches!(
                read_back(&mut gpu, &tiled),
                Err(GpuError::Unsupported(_))
            ));
        }
        clean(&gpu);
    }

    /// Imported on a multithreaded runtime, while drawing nothing else:
    /// the async form, through the scope.
    #[test]
    fn async_imports_on_tokio() {
        let Some(gpu) = gpu() else { return };
        if !imports(&gpu) {
            return;
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .unwrap();
        let out = runtime.block_on(async {
            let mut gpu = gpu.clone();
            let buf = real(device_buffer());
            tokio::spawn(async move {
                gpu.acquire_send(Import::new(&buf), async |gpu, image| {
                    let mut out = vec![0; 16];
                    gpu.perform_send(DownloadImage::new(*image, &mut out))
                        .await?;
                    Ok::<_, GpuError>(out)
                })
                .await
            })
            .await
            .unwrap()
        });
        if refused_memfd(&out) {
            return;
        }
        assert_eq!(out.unwrap(), PIXELS);
        clean(&gpu);
    }
}
