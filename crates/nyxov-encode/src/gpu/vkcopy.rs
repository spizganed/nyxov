//! NVIDIA import without the graphics engine: a Vulkan queue that can only
//! transfer (the copy engine) copies the DMA-BUF into a linear buffer. CUDA
//! maps the memory of the buffer, so NVENC reads the copy as it is and
//! converts the RGB itself.
//!
//! The mouse pointer of a direct capture is drawn by the CPU into the few
//! pixels under it, which the queue reads and writes back.
//!
//! The copy keeps the size (an odd one loses its last row or column) and the
//! bytes. The caller sends other frames through GL.
//!
//! All unsafe Vulkan calls are in this module.

use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use ash::{Entry, vk};
use ffmpeg_next::ffi;
use ffmpeg_next::frame;
use libloading::Library;

use super::cuda::{CudaBuffer, CudaMemoryApi};
use super::egl::ImageKey;
use super::pointer::{self, Area};
use super::{BufRef, DmaBuf, ImportError, err, hw_frames};

/// Most DMA-BUF images that stay imported, as in the GL path.
const IMAGE_CACHE: usize = 8;
/// An image that no copy used in this many copies is freed.
const IMAGE_MAX_IDLE: u64 = 300;
/// Most buffers for NVENC. It holds one for each frame in work (2 B-frames
/// and the reorder), and the pipeline holds the last one.
const MAX_BUFFERS: usize = 24;
/// The row alignment of the buffers, as FFmpeg aligns CUDA frames.
const PITCH_ALIGN: u32 = 256;
/// `DRM_FORMAT_MOD_LINEAR`.
const LINEAR: u64 = 0;

fn vk_err(what: &'static str) -> impl Fn(vk::Result) -> ImportError {
    move |e| ImportError::new(format!("{what}: {e}"))
}

type NegotiateVersion = unsafe extern "system" fn(*mut u32) -> vk::Result;

/// The version of the interface between the Vulkan loader and a driver that
/// we ask for. All drivers that we support know it.
const DRIVER_INTERFACE: u32 = 5;

/// The process-wide Vulkan instance, straight from the NVIDIA driver (the
/// entry points that the Vulkan loader uses). The loader would also load the
/// drivers of the other vendors, and the implicit layers of Steam and MangoHud
/// could hook the instance.
///
/// It is never destroyed: with the driver 620.85, `vkDestroyInstance` also
/// shuts down the EGL display of the process, and the GL path then fails with
/// `EGL_NOT_INITIALIZED`.
fn instance() -> Result<&'static ash::Instance, ImportError> {
    static INSTANCE: OnceLock<Result<(ash::Instance, Library), String>> = OnceLock::new();
    let open = || {
        // SAFETY: the driver runs no init code that depends on us.
        let lib = unsafe {
            Library::new("libEGL_nvidia.so.0").or_else(|_| Library::new("libGLX_nvidia.so.0"))
        }
        .map_err(|e| format!("NVIDIA Vulkan driver: {e}"))?;
        // SAFETY: both symbols have these types in the driver interface of
        // the Vulkan loader. The library stays loaded next to the instance.
        let entry = unsafe {
            let negotiate = *lib
                .get::<NegotiateVersion>(b"vk_icdNegotiateLoaderICDInterfaceVersion\0")
                .map_err(|e| e.to_string())?;
            let get_instance_proc_addr = *lib
                .get::<vk::PFN_vkGetInstanceProcAddr>(b"vk_icdGetInstanceProcAddr\0")
                .map_err(|e| e.to_string())?;
            let mut version = DRIVER_INTERFACE;
            negotiate(&mut version)
                .result()
                .map_err(|e| format!("Vulkan driver interface: {e}"))?;
            Entry::from_static_fn(ash::StaticFn {
                get_instance_proc_addr,
            })
        };
        let app = vk::ApplicationInfo::default()
            .application_name(c"nyxov")
            .api_version(vk::API_VERSION_1_2);
        let info = vk::InstanceCreateInfo::default().application_info(&app);
        // SAFETY: `info` and `app` live during the call.
        let instance = unsafe { entry.create_instance(&info, None) }
            .map_err(|e| format!("vkCreateInstance: {e}"))?;
        Ok((instance, lib))
    };
    INSTANCE
        .get_or_init(open)
        .as_ref()
        .map(|(i, _)| i)
        .map_err(|e: &String| ImportError::new(e.clone()))
}

/// A Vulkan device with one queue of a transfer-only family.
pub(super) struct Device {
    /// The UUID of the GPU. CUDA gives the same one.
    pub(super) uuid: [u8; 16],
    device: ash::Device,
    memory_fd: ash::khr::external_memory_fd::Device,
    physical: vk::PhysicalDevice,
    memory: vk::PhysicalDeviceMemoryProperties,
    family: u32,
    queue: vk::Queue,
    instance: &'static ash::Instance,
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: each owner of an object of the device holds an `Arc` of
        // this value and frees the object before the `Arc`.
        unsafe { self.device.destroy_device(None) };
    }
}

/// The first queue family that can transfer and nothing else that runs on
/// another engine. NVIDIA also sets the transfer bit on its video families.
fn transfer_family(families: &[vk::QueueFamilyProperties]) -> Option<u32> {
    let other = vk::QueueFlags::GRAPHICS
        | vk::QueueFlags::COMPUTE
        | vk::QueueFlags::VIDEO_DECODE_KHR
        | vk::QueueFlags::VIDEO_ENCODE_KHR
        | vk::QueueFlags::OPTICAL_FLOW_NV;
    families
        .iter()
        .position(|f| {
            f.queue_count > 0
                && f.queue_flags.contains(vk::QueueFlags::TRANSFER)
                && !f.queue_flags.intersects(other)
        })
        .map(|i| i as u32)
}

impl Device {
    /// Opens the GPU from [`super::set_render_gpu`], else the first one of the
    /// NVIDIA driver.
    pub(super) fn open() -> Result<Self, ImportError> {
        let vki = instance()?;
        let render = super::render_gpu();
        // SAFETY: a plain query on a live instance.
        let mut gpus: Vec<_> = unsafe { vki.enumerate_physical_devices() }
            .map_err(vk_err("vkEnumeratePhysicalDevices"))?
            .into_iter()
            .filter_map(|p| {
                let mut id = vk::PhysicalDeviceIDProperties::default();
                let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
                // SAFETY: `p` is a device of the instance; `props` is valid.
                unsafe { vki.get_physical_device_properties2(p, &mut props) };
                let props = props.properties;
                let chosen = render.is_some_and(|(v, d)| {
                    (props.vendor_id, props.device_id) == (v.into(), d.into())
                });
                (props.api_version >= vk::API_VERSION_1_2).then_some((!chosen, p, id.device_uuid))
            })
            .collect();
        // Stable: the driver's order stays among the others.
        gpus.sort_by_key(|&(other, ..)| other);
        let &(_, physical, uuid) = gpus
            .first()
            .ok_or_else(|| ImportError::new("no NVIDIA GPU with Vulkan 1.2"))?;
        // SAFETY: `physical` is a device of the instance.
        let (families, memory) = unsafe {
            (
                vki.get_physical_device_queue_family_properties(physical),
                vki.get_physical_device_memory_properties(physical),
            )
        };
        let family = transfer_family(&families)
            .ok_or_else(|| ImportError::new("no transfer-only Vulkan queue"))?;
        let extensions = [
            ash::khr::external_memory_fd::NAME.as_ptr(),
            ash::ext::external_memory_dma_buf::NAME.as_ptr(),
            ash::ext::image_drm_format_modifier::NAME.as_ptr(),
            ash::ext::queue_family_foreign::NAME.as_ptr(),
        ];
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&[0.0])];
        let info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&extensions);
        // SAFETY: `info` and all that it points to live during the call. The
        // call fails when an extension is missing.
        let device = unsafe { vki.create_device(physical, &info, None) }
            .map_err(vk_err("vkCreateDevice"))?;
        Ok(Self {
            uuid,
            memory_fd: ash::khr::external_memory_fd::Device::new(vki, &device),
            // SAFETY: the device has one queue of this family.
            queue: unsafe { device.get_device_queue(family, 0) },
            device,
            physical,
            memory,
            family,
            instance: vki,
        })
    }

    /// The first memory type of `bits` with `flags`.
    fn memory_type(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> Option<u32> {
        (0..self.memory.memory_type_count).find(|&i| {
            bits & (1 << i) != 0
                && self.memory.memory_types[i as usize]
                    .property_flags
                    .contains(flags)
        })
    }

    /// The modifiers of `format` that the copy can read.
    fn modifiers(&self, format: vk::Format) -> Vec<u64> {
        let vki = self.instance;
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut props = vk::FormatProperties2::default().push_next(&mut list);
        // SAFETY: a list without an array asks for the count only.
        unsafe { vki.get_physical_device_format_properties2(self.physical, format, &mut props) };
        let n = list.drm_format_modifier_count as usize;
        let mut mods = vec![vk::DrmFormatModifierPropertiesEXT::default(); n];
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
            .drm_format_modifier_properties(&mut mods);
        let mut props = vk::FormatProperties2::default().push_next(&mut list);
        // SAFETY: the list has room for `n` entries.
        unsafe { vki.get_physical_device_format_properties2(self.physical, format, &mut props) };
        mods.into_iter()
            .filter(|m| {
                m.drm_format_modifier_plane_count == 1
                    && m.drm_format_modifier_tiling_features
                        .contains(vk::FormatFeatureFlags::TRANSFER_SRC)
            })
            .map(|m| m.drm_format_modifier)
            .collect()
    }

    /// Fails when an image of this layout cannot be imported and copied from.
    fn check_layout(
        &self,
        format: vk::Format,
        modifier: u64,
        (w, h): (u32, u32),
    ) -> Result<(), ImportError> {
        let vki = self.instance;
        if !self.modifiers(format).contains(&modifier) {
            return err(format!("Vulkan cannot copy from modifier {modifier:#x}"));
        }
        let mut drm = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
            .drm_format_modifier(modifier)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let info = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(format)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::TRANSFER_SRC)
            .push_next(&mut drm)
            .push_next(&mut external);
        let mut external = vk::ExternalImageFormatProperties::default();
        let mut props = vk::ImageFormatProperties2::default().push_next(&mut external);
        // SAFETY: both chains are valid and live during the call.
        unsafe {
            vki.get_physical_device_image_format_properties2(self.physical, &info, &mut props)
        }
        .map_err(vk_err("vkGetPhysicalDeviceImageFormatProperties2"))?;
        let max = props.image_format_properties.max_extent;
        let importable = external
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE);
        if !importable || w > max.width || h > max.height {
            return err(format!("Vulkan cannot import {w}x{h} of {modifier:#x}"));
        }
        Ok(())
    }
}

/// An image or a buffer with its memory.
struct Bound<T: Handle> {
    vk: Arc<Device>,
    handle: T,
    memory: vk::DeviceMemory,
}

/// The Vulkan handles that `Bound` can own.
trait Handle: Copy {
    /// # Safety
    /// `self` is a handle of `device` that the GPU does not use.
    unsafe fn destroy(self, device: &ash::Device);
}

impl Handle for vk::Image {
    unsafe fn destroy(self, device: &ash::Device) {
        // SAFETY: see the trait contract.
        unsafe { device.destroy_image(self, None) }
    }
}

impl Handle for vk::Buffer {
    unsafe fn destroy(self, device: &ash::Device) {
        // SAFETY: see the trait contract.
        unsafe { device.destroy_buffer(self, None) }
    }
}

impl<T: Handle> Drop for Bound<T> {
    fn drop(&mut self) {
        // SAFETY: this value owns both handles (a null memory is ignored).
        // `VkCopy::copy` returns only after the GPU is done with them.
        unsafe {
            self.handle.destroy(&self.vk.device);
            self.vk.device.free_memory(self.memory, None);
        }
    }
}

/// Imports `buf` as an image to copy from.
fn import_image(
    vk: &Arc<Device>,
    buf: &DmaBuf<'_>,
    format: vk::Format,
) -> Result<Bound<vk::Image>, ImportError> {
    let [plane] = buf.planes.as_slice() else {
        return err(format!("{} planes", buf.planes.len()));
    };
    vk.check_layout(format, buf.modifier, (buf.width, buf.height))?;
    let dma_buf = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
    let layout = [vk::SubresourceLayout::default()
        .offset(plane.offset.into())
        .row_pitch(plane.pitch.into())];
    let mut drm = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(buf.modifier)
        .plane_layouts(&layout);
    let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(dma_buf);
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(extent(buf.width, buf.height))
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::TRANSFER_SRC)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut drm)
        .push_next(&mut external);
    // SAFETY: `info` and its chain live during the call.
    let handle = unsafe { vk.device.create_image(&info, None) }.map_err(vk_err("vkCreateImage"))?;
    let mut image = Bound {
        vk: Arc::clone(vk),
        handle,
        memory: vk::DeviceMemory::null(),
    };
    let mut of_fd = vk::MemoryFdPropertiesKHR::default();
    // SAFETY: the image and the fd are live, and `of_fd` is a valid out value.
    let req = unsafe {
        vk.memory_fd
            .get_memory_fd_properties(dma_buf, plane.fd.as_raw_fd(), &mut of_fd)
            .map_err(vk_err("vkGetMemoryFdPropertiesKHR"))?;
        vk.device.get_image_memory_requirements(handle)
    };
    let index = vk
        .memory_type(
            req.memory_type_bits & of_fd.memory_type_bits,
            vk::MemoryPropertyFlags::empty(),
        )
        .ok_or_else(|| ImportError::new("no memory type for the DMA-BUF"))?;
    let fd = plane
        .fd
        .try_clone_to_owned()
        .map_err(|e| ImportError::new(format!("dup: {e}")))?;
    let mut import = vk::ImportMemoryFdInfoKHR::default()
        .handle_type(dma_buf)
        .fd(fd.as_raw_fd());
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(handle);
    let info = vk::MemoryAllocateInfo::default()
        .allocation_size(req.size)
        .memory_type_index(index)
        .push_next(&mut import)
        .push_next(&mut dedicated);
    // SAFETY: `info` and its chain live during the call.
    image.memory = unsafe { vk.device.allocate_memory(&info, None) }
        .map_err(vk_err("vkAllocateMemory (DMA-BUF)"))?;
    // Vulkan owns the fd after a successful import.
    let _ = fd.into_raw_fd();
    // SAFETY: both are new handles of the device, not bound yet.
    unsafe { vk.device.bind_image_memory(handle, image.memory, 0) }
        .map_err(vk_err("vkBindImageMemory"))?;
    Ok(image)
}

/// A new device-local buffer of `size` bytes, its memory as an fd and the
/// size of the memory.
fn export_buffer(
    vk: &Arc<Device>,
    size: u64,
) -> Result<(Bound<vk::Buffer>, OwnedFd, u64), ImportError> {
    let opaque = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
    let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(opaque);
    let info = vk::BufferCreateInfo::default()
        .size(size)
        .usage(vk::BufferUsageFlags::TRANSFER_DST)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .push_next(&mut external);
    // SAFETY: `info` and its chain live during the call.
    let handle =
        unsafe { vk.device.create_buffer(&info, None) }.map_err(vk_err("vkCreateBuffer"))?;
    let mut buffer = Bound {
        vk: Arc::clone(vk),
        handle,
        memory: vk::DeviceMemory::null(),
    };
    // SAFETY: the buffer is a live handle of the device.
    let req = unsafe { vk.device.get_buffer_memory_requirements(handle) };
    let index = vk
        .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .ok_or_else(|| ImportError::new("no device memory for the copy"))?;
    let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(opaque);
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(handle);
    let info = vk::MemoryAllocateInfo::default()
        .allocation_size(req.size)
        .memory_type_index(index)
        .push_next(&mut export)
        .push_next(&mut dedicated);
    // SAFETY: `info` and its chain live during the call.
    buffer.memory =
        unsafe { vk.device.allocate_memory(&info, None) }.map_err(vk_err("vkAllocateMemory"))?;
    let get = vk::MemoryGetFdInfoKHR::default()
        .memory(buffer.memory)
        .handle_type(opaque);
    // SAFETY: both are new handles of the device, not bound yet. The memory
    // was allocated for export as an opaque fd, and the new fd is ours.
    let fd = unsafe {
        vk.device
            .bind_buffer_memory(handle, buffer.memory, 0)
            .map_err(vk_err("vkBindBufferMemory"))?;
        OwnedFd::from_raw_fd(
            vk.memory_fd
                .get_memory_fd(&get)
                .map_err(vk_err("vkGetMemoryFdKHR"))?,
        )
    };
    Ok((buffer, fd, req.size))
}

/// A buffer in RAM that the CPU and the copy engine use in turn: the pixels
/// under the mouse pointer.
struct Staging {
    buffer: Bound<vk::Buffer>,
    /// The mapped memory. Freeing the memory unmaps it.
    map: *mut u8,
    size: usize,
}

// SAFETY: `map` belongs to `buffer`, and one thread at a time uses both.
unsafe impl Send for Staging {}

impl Staging {
    fn new(vk: &Arc<Device>, size: usize) -> Result<Self, ImportError> {
        let info = vk::BufferCreateInfo::default()
            .size(size as u64)
            .usage(vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: `info` lives during the call.
        let handle =
            unsafe { vk.device.create_buffer(&info, None) }.map_err(vk_err("vkCreateBuffer"))?;
        let mut buffer = Bound {
            vk: Arc::clone(vk),
            handle,
            memory: vk::DeviceMemory::null(),
        };
        // SAFETY: the buffer is a live handle of the device.
        let req = unsafe { vk.device.get_buffer_memory_requirements(handle) };
        let shared = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        // The CPU reads it: cached memory is much faster.
        let index = vk
            .memory_type(
                req.memory_type_bits,
                shared | vk::MemoryPropertyFlags::HOST_CACHED,
            )
            .or_else(|| vk.memory_type(req.memory_type_bits, shared))
            .ok_or_else(|| ImportError::new("no shared memory for the pointer"))?;
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(index);
        // SAFETY: new handles of the device, not bound or mapped yet.
        let map = unsafe {
            buffer.memory = vk
                .device
                .allocate_memory(&info, None)
                .map_err(vk_err("vkAllocateMemory (pointer)"))?;
            vk.device
                .bind_buffer_memory(handle, buffer.memory, 0)
                .map_err(vk_err("vkBindBufferMemory"))?;
            vk.device
                .map_memory(
                    buffer.memory,
                    0,
                    vk::WHOLE_SIZE,
                    vk::MemoryMapFlags::empty(),
                )
                .map_err(vk_err("vkMapMemory"))?
        };
        Ok(Self {
            buffer,
            map: map.cast(),
            size,
        })
    }

    /// The first `len` bytes. The GPU does not use the buffer now.
    fn bytes(&mut self, len: usize) -> &mut [u8] {
        assert!(len <= self.size);
        // SAFETY: the mapping has `size` bytes, and each GPU copy is waited
        // for (`Commands::run`).
        unsafe { std::slice::from_raw_parts_mut(self.map, len) }
    }
}

/// The Vulkan format of a DRM fourcc and the format of the frame for NVENC.
/// The frame ignores the alpha bytes, so ARGB and XRGB give the same one.
pub(super) fn formats(fourcc: u32) -> Option<(vk::Format, ffi::AVPixelFormat)> {
    use ffi::AVPixelFormat as P;
    Some(match &fourcc.to_le_bytes() {
        b"XR24" | b"AR24" => (vk::Format::B8G8R8A8_UNORM, P::AV_PIX_FMT_BGR0),
        b"XB24" | b"AB24" => (vk::Format::R8G8B8A8_UNORM, P::AV_PIX_FMT_RGB0),
        // A 10-bit desktop (KMS). NVENC takes it and writes 8 bits.
        b"XR30" | b"AR30" => (
            vk::Format::A2R10G10B10_UNORM_PACK32,
            P::AV_PIX_FMT_X2RGB10LE,
        ),
        b"XB30" | b"AB30" => (
            vk::Format::A2B10G10R10_UNORM_PACK32,
            P::AV_PIX_FMT_X2BGR10LE,
        ),
        _ => return None,
    })
}

fn extent(width: u32, height: u32) -> vk::Extent3D {
    vk::Extent3D {
        width,
        height,
        depth: 1,
    }
}

/// One buffer that NVENC reads.
struct Slot {
    /// Freed before the Vulkan memory that it maps.
    cuda: CudaBuffer,
    buffer: Bound<vk::Buffer>,
    /// A frame refers to the buffer.
    busy: AtomicBool,
}

/// The buffers of one frames context. The frames context holds it, and so
/// does each frame: NVENC keeps a buffer registered until it closes, and it
/// holds the frames context until then.
struct Pool {
    slots: Mutex<Vec<Arc<Slot>>>,
    pitch: u32,
    height: u32,
}

impl Pool {
    /// A buffer that no frame uses, now marked busy.
    fn take(&self, vk: &Arc<Device>, cuda: &CudaMemoryApi) -> Result<Arc<Slot>, ImportError> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(s) = slots.iter().find(|s| !s.busy.swap(true, Ordering::Acquire)) {
            return Ok(Arc::clone(s));
        }
        if slots.len() >= MAX_BUFFERS {
            return err("the encoder holds all buffers");
        }
        let size = u64::from(self.pitch) * u64::from(self.height);
        let (buffer, fd, allocated) = export_buffer(vk, size)?;
        let slot = Arc::new(Slot {
            cuda: cuda.import(fd, allocated, size)?,
            buffer,
            busy: AtomicBool::new(true),
        });
        slots.push(Arc::clone(&slot));
        Ok(slot)
    }
}

/// Frees a frame: its buffer can take the next copy.
unsafe extern "C" fn release_slot(opaque: *mut c_void, _data: *mut u8) {
    // SAFETY: `opaque` is the `Arc<Slot>` that `wrap` gave to the buffer
    // reference, and FFmpeg calls this once.
    let slot = unsafe { Arc::from_raw(opaque.cast_const().cast::<Slot>()) };
    slot.busy.store(false, Ordering::Release);
}

/// Frees the `Arc<Pool>` of a frames context.
unsafe extern "C" fn release_pool(ctx: *mut ffi::AVHWFramesContext) {
    // SAFETY: `VkCopy::frames` stored an `Arc<Pool>` in `user_opaque`, and
    // FFmpeg calls this once, when the last reference goes.
    drop(unsafe { Arc::from_raw((*ctx).user_opaque.cast_const().cast::<Pool>()) });
}

/// A CUDA frame of `frames` on the memory of `slot`. The slot is free again
/// when the last reference to the frame goes, or when this fails.
fn wrap(
    slot: Arc<Slot>,
    pool: &Pool,
    frames: &BufRef,
    (w, h): (u32, u32),
) -> Result<frame::Video, ImportError> {
    let data = slot.cuda.ptr() as *mut u8;
    let size = pool.pitch as usize * pool.height as usize;
    let opaque = Arc::into_raw(slot).cast_mut().cast::<c_void>();
    let mut out = frame::Video::empty();
    // SAFETY: `out` is a valid empty frame. FFmpeg never reads `data` on the
    // CPU: the format says that it is a CUDA address. `release_slot` frees
    // `opaque` once: with the buffer reference, or here when there is none.
    unsafe {
        let buf = ffi::av_buffer_create(data, size, Some(release_slot), opaque, 0);
        if buf.is_null() {
            release_slot(opaque, data);
            return err("av_buffer_create: out of memory");
        }
        let f = out.as_mut_ptr();
        (*f).buf[0] = buf;
        (*f).data[0] = data;
        (*f).linesize[0] = pool.pitch as i32;
        (*f).format = ffi::AVPixelFormat::AV_PIX_FMT_CUDA as i32;
        (*f).width = w as i32;
        (*f).height = h as i32;
        (*f).hw_frames_ctx = frames.new_ref()?.into_raw();
    }
    Ok(out)
}

/// The command buffer and the fence of the one copy that runs at a time.
struct Commands {
    vk: Arc<Device>,
    pool: vk::CommandPool,
    buffer: vk::CommandBuffer,
    fence: vk::Fence,
}

impl Commands {
    fn new(vk: &Arc<Device>) -> Result<Self, ImportError> {
        let mut c = Self {
            vk: Arc::clone(vk),
            pool: vk::CommandPool::null(),
            buffer: vk::CommandBuffer::null(),
            fence: vk::Fence::null(),
        };
        let info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(vk.family);
        // SAFETY: the infos live during the calls. `c` frees what exists when
        // a later call fails.
        unsafe {
            c.pool = vk
                .device
                .create_command_pool(&info, None)
                .map_err(vk_err("vkCreateCommandPool"))?;
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(c.pool)
                .command_buffer_count(1);
            c.buffer = vk
                .device
                .allocate_command_buffers(&info)
                .map_err(vk_err("vkAllocateCommandBuffers"))?[0];
            c.fence = vk
                .device
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .map_err(vk_err("vkCreateFence"))?;
        }
        Ok(c)
    }

    /// Runs what `record` puts into the command buffer, and waits until the
    /// GPU is done. After an error nothing runs.
    fn run(&self, record: impl FnOnce(&ash::Device, vk::CommandBuffer)) -> Result<(), ImportError> {
        let d = &self.vk.device;
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        let commands = [self.buffer];
        let submit = [vk::SubmitInfo::default().command_buffers(&commands)];
        // SAFETY: the last run is done (this function waits), so the command
        // buffer and the fence are free. `&self` is used by one thread at a
        // time (the importer is not `Sync`), which the queue needs.
        unsafe {
            d.begin_command_buffer(self.buffer, &begin)
                .map_err(vk_err("vkBeginCommandBuffer"))?;
            record(d, self.buffer);
            d.end_command_buffer(self.buffer)
                .map_err(vk_err("vkEndCommandBuffer"))?;
            d.reset_fences(&[self.fence])
                .map_err(vk_err("vkResetFences"))?;
            d.queue_submit(self.vk.queue, &submit, self.fence)
                .map_err(vk_err("vkQueueSubmit"))?;
            if let Err(e) = d.wait_for_fences(&[self.fence], true, u64::MAX) {
                // Out of memory leaves the copy running. A lost device does
                // not run anything.
                let _ = d.queue_wait_idle(self.vk.queue);
                return err(format!("vkWaitForFences: {e}"));
            }
        }
        Ok(())
    }

    /// Copies `image` into `buffer`, and with `under` also this area into the
    /// staging buffer. On return the DMA-BUF can go back to its producer.
    /// Without `under` CUDA can read `buffer`, else after `put`.
    fn copy(
        &self,
        image: vk::Image,
        buffer: vk::Buffer,
        pitch: u32,
        (w, h): (u32, u32),
        under: Option<(vk::Buffer, Area)>,
    ) -> Result<(), ImportError> {
        let family = self.vk.family;
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(1)
            .layer_count(1);
        // The producer is no Vulkan queue: the image comes from the foreign
        // family and goes back to it. That keeps its pixels.
        let from_producer = vk::ImageMemoryBarrier::default()
            .image(image)
            .subresource_range(range)
            .old_layout(vk::ImageLayout::GENERAL)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
            .dst_queue_family_index(family)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ);
        let to_producer = vk::ImageMemoryBarrier::default()
            .image(image)
            .subresource_range(range)
            .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(family)
            .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT);
        let color = vk::ImageSubresourceLayers::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .layer_count(1);
        let region = vk::BufferImageCopy::default()
            .buffer_row_length(pitch / 4)
            .image_subresource(color)
            .image_extent(extent(w, h));
        let none = vk::DependencyFlags::empty();
        let transfer = vk::PipelineStageFlags::TRANSFER;
        // SAFETY: the handles belong to the device, the image has `w` x `h`
        // pixels of 4 bytes and the buffer `h` rows of `pitch` bytes. The
        // area lies in the image, and the staging buffer has room for it.
        self.run(|d, c| unsafe {
            d.cmd_pipeline_barrier(
                c,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                transfer,
                none,
                &[],
                &[],
                &[from_producer],
            );
            let from = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
            d.cmd_copy_image_to_buffer(c, image, from, buffer, &[region]);
            let mut after = vec![];
            if let Some((staging, a)) = under {
                let region = vk::BufferImageCopy::default()
                    .image_subresource(color)
                    .image_offset(vk::Offset3D {
                        x: a.x as i32,
                        y: a.y as i32,
                        z: 0,
                    })
                    .image_extent(extent(a.w, a.h));
                d.cmd_copy_image_to_buffer(c, image, from, staging, &[region]);
                let to_cpu = vk::BufferMemoryBarrier::default()
                    .buffer(staging)
                    .size(vk::WHOLE_SIZE)
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::HOST_READ)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
                d.cmd_pipeline_barrier(
                    c,
                    transfer,
                    vk::PipelineStageFlags::HOST,
                    none,
                    &[],
                    &[to_cpu],
                    &[],
                );
            } else {
                after.push(to_cuda(buffer, family));
            }
            d.cmd_pipeline_barrier(
                c,
                transfer,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                none,
                &[],
                &after,
                &[to_producer],
            );
        })
    }

    /// Writes the rows of `a` from the staging buffer into `buffer`, after a
    /// `copy` with `under`. Then CUDA can read it.
    fn put(
        &self,
        staging: vk::Buffer,
        buffer: vk::Buffer,
        pitch: u32,
        a: Area,
    ) -> Result<(), ImportError> {
        let row = u64::from(a.w) * 4;
        let rows: Vec<_> = (0..u64::from(a.h))
            .map(|i| vk::BufferCopy {
                src_offset: i * row,
                dst_offset: (u64::from(a.y) + i) * u64::from(pitch) + u64::from(a.x) * 4,
                size: row,
            })
            .collect();
        let after_copy = vk::BufferMemoryBarrier::default()
            .buffer(buffer)
            .size(vk::WHOLE_SIZE)
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
        let none = vk::DependencyFlags::empty();
        let transfer = vk::PipelineStageFlags::TRANSFER;
        // SAFETY: the handles belong to the device, and the area lies in the
        // buffer. The submit makes the writes of the CPU visible.
        self.run(|d, c| unsafe {
            d.cmd_pipeline_barrier(c, transfer, transfer, none, &[], &[after_copy], &[]);
            d.cmd_copy_buffer(c, staging, buffer, &rows);
            d.cmd_pipeline_barrier(
                c,
                transfer,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                none,
                &[],
                &[to_cuda(buffer, self.vk.family)],
                &[],
            );
        })
    }
}

/// Gives `buffer` to CUDA.
fn to_cuda(buffer: vk::Buffer, family: u32) -> vk::BufferMemoryBarrier<'static> {
    vk::BufferMemoryBarrier::default()
        .buffer(buffer)
        .size(vk::WHOLE_SIZE)
        .src_queue_family_index(family)
        .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
}

impl Drop for Commands {
    fn drop(&mut self) {
        // SAFETY: `copy` waits, so nothing runs. Null handles are ignored,
        // and the pool frees its command buffer.
        unsafe {
            self.vk.device.destroy_fence(self.fence, None);
            self.vk.device.destroy_command_pool(self.pool, None);
        }
    }
}

struct Image {
    key: ImageKey,
    /// Keeps the inode of `key` taken.
    _fd: OwnedFd,
    image: Bound<vk::Image>,
    /// The copy count at the last use.
    used: u64,
}

/// The copy-engine importer.
pub(super) struct VkCopy {
    images: Vec<Image>,
    copies: u64,
    /// The frames contexts of the current size, one for each kind of data:
    /// NVENC keeps a buffer registered with the format of its first frame.
    frames: Vec<(ffi::AVPixelFormat, BufRef, Arc<Pool>)>,
    /// The last answer of `can_copy`: each frame asks.
    copyable: Option<(u32, u64, bool)>,
    /// For the pixels under the pointer, from the first frame with one.
    staging: Option<Staging>,
    commands: Commands,
    cuda: CudaMemoryApi,
    vk: Arc<Device>,
}

impl VkCopy {
    pub(super) fn open(vk: Device, cuda: CudaMemoryApi) -> Result<Self, ImportError> {
        let vk = Arc::new(vk);
        log::info!("Vulkan copy: queue family {} (transfer only)", vk.family);
        Ok(Self {
            images: Vec::new(),
            copies: 0,
            frames: Vec::new(),
            copyable: None,
            staging: None,
            commands: Commands::new(&vk)?,
            cuda,
            vk,
        })
    }

    /// How many copies there were.
    #[cfg(test)]
    pub(super) fn copies(&self) -> u64 {
        self.copies
    }

    /// The modifiers to offer to the compositor for a DRM fourcc.
    pub(super) fn modifiers(&self, fourcc: u32) -> Vec<u64> {
        let mut mods = formats(fourcc).map_or(Vec::new(), |(f, _)| self.vk.modifiers(f));
        // GL cannot scale a linear buffer, and it is slow to draw into.
        mods.retain(|&m| m != LINEAR && self.can_copy_now(fourcc, m));
        // The order of the EGL list.
        mods.sort_unstable();
        mods
    }

    fn can_copy_now(&self, fourcc: u32, modifier: u64) -> bool {
        formats(fourcc).is_some_and(|(f, _)| self.vk.check_layout(f, modifier, (1, 1)).is_ok())
    }

    /// Whether the copy can read buffers of this format and modifier.
    pub(super) fn can_copy(&mut self, fourcc: u32, modifier: u64) -> bool {
        match self.copyable {
            Some((f, m, ok)) if (f, m) == (fourcc, modifier) => ok,
            _ => {
                let ok = self.can_copy_now(fourcc, modifier);
                self.copyable = Some((fourcc, modifier, ok));
                ok
            }
        }
    }

    /// Copies the top left `w` x `h` pixels of `buf` into a new frame, of the
    /// size of the last `new_size`. `buf` is at least that large. On return, also with an error, the GPU does not read `buf` any
    /// more.
    pub(super) fn import(
        &mut self,
        buf: &DmaBuf<'_>,
        (w, h): (u32, u32),
    ) -> Result<frame::Video, ImportError> {
        let (format, sw) = formats(buf.fourcc)
            .ok_or_else(|| ImportError::new(format!("no Vulkan format for {:#x}", buf.fourcc)))?;
        self.copies += 1;
        let image = self.image(buf, format)?;
        self.frames(sw, (w, h))?;
        let (_, frames, pool) = (self.frames.iter().find(|f| f.0 == sw))
            .ok_or_else(|| ImportError::new("no Vulkan buffers"))?;
        let slot = pool.take(&self.vk, &self.cuda)?;
        let buffer = slot.buffer.handle;
        // The frame owns the slot from here on, also when the copy fails.
        let out = wrap(slot, pool, frames, (w, h))?;
        let pitch = pool.pitch;
        let under = (buf.cursor.as_ref()).and_then(|c| pointer::area(c, (w, h)));
        let (Some(cursor), Some(a)) = (&buf.cursor, under) else {
            self.commands.copy(image, buffer, pitch, (w, h), None)?;
            return Ok(out);
        };
        let len = a.w as usize * a.h as usize * 4;
        if self.staging.as_ref().is_none_or(|s| s.size < len) {
            self.staging = None;
            self.staging = Some(Staging::new(
                &self.vk,
                len.next_power_of_two().max(1 << 14),
            )?);
        }
        let staging = self.staging.as_mut().expect("the staging buffer is set");
        let handle = staging.buffer.handle;
        (self.commands).copy(image, buffer, pitch, (w, h), Some((handle, a)))?;
        if !pointer::blend(cursor, (w, h), a, sw, staging.bytes(len)) {
            return err("no pointer in this format");
        }
        self.commands.put(handle, buffer, pitch, a)?;
        Ok(out)
    }

    /// The image of `buf`, imported on its first frame.
    fn image(&mut self, buf: &DmaBuf<'_>, format: vk::Format) -> Result<vk::Image, ImportError> {
        let now = self.copies;
        self.images.retain(|i| now - i.used <= IMAGE_MAX_IDLE);
        let key = ImageKey::of(buf).ok_or_else(|| ImportError::new("fstat of the DMA-BUF"))?;
        if let Some(i) = self.images.iter_mut().find(|i| i.key == key) {
            i.used = now;
            return Ok(i.image.handle);
        }
        log::debug!("Vulkan copy: new buffer {key:?}");
        let image = import_image(&self.vk, buf, format)?;
        let fd = (buf.planes[0].fd.try_clone_to_owned())
            .map_err(|e| ImportError::new(format!("dup: {e}")))?;
        if self.images.len() >= IMAGE_CACHE
            && let Some(lru) = (0..self.images.len()).min_by_key(|&i| self.images[i].used)
        {
            self.images.swap_remove(lru);
        }
        let handle = image.handle;
        self.images.push(Image {
            key,
            _fd: fd,
            image,
            used: now,
        });
        Ok(handle)
    }

    /// The frames have another size from now on.
    pub(super) fn new_size(&mut self) {
        self.frames.clear();
    }

    /// The frames context of `sw` data (4 bytes a pixel) for the current
    /// size. The buffers live until the last reference to it goes.
    pub(super) fn frames(
        &mut self,
        sw: ffi::AVPixelFormat,
        size: (u32, u32),
    ) -> Result<BufRef, ImportError> {
        if let Some((_, f, _)) = self.frames.iter().find(|f| f.0 == sw) {
            return f.new_ref();
        }
        let ctx = hw_frames(
            self.cuda.device(),
            ffi::AVPixelFormat::AV_PIX_FMT_CUDA,
            sw,
            size.0,
            size.1,
            0,
        )?;
        let pool = Arc::new(Pool {
            slots: Mutex::new(Vec::new()),
            pitch: (size.0 * 4).next_multiple_of(PITCH_ALIGN),
            height: size.1,
        });
        // SAFETY: `ctx` is a new `AVHWFramesContext` that only we use.
        // `release_pool` frees the `Arc` when FFmpeg frees the context.
        unsafe {
            let c = (*ctx.as_ptr()).data.cast::<ffi::AVHWFramesContext>();
            (*c).user_opaque = Arc::into_raw(Arc::clone(&pool)).cast_mut().cast();
            (*c).free = Some(release_pool);
        }
        self.frames.push((sw, ctx.new_ref()?, pool));
        Ok(ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_family_skips_the_other_engines() {
        use vk::QueueFlags as F;
        let family = |flags| vk::QueueFamilyProperties {
            queue_flags: flags,
            queue_count: 1,
            ..Default::default()
        };
        // An RTX 2060.
        let mut families = vec![
            family(F::GRAPHICS | F::COMPUTE | F::TRANSFER | F::SPARSE_BINDING),
            family(F::COMPUTE | F::TRANSFER | F::SPARSE_BINDING),
            family(F::TRANSFER | F::VIDEO_DECODE_KHR),
            family(F::TRANSFER | F::SPARSE_BINDING),
        ];
        assert_eq!(transfer_family(&families), Some(3));
        families.pop();
        assert_eq!(transfer_family(&families), None);
    }
}
