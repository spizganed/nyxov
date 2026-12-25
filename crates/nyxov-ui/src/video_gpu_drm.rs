//! The source of [`super::Target`] for VA-API (AMD and Intel): `scale_vaapi`
//! gives a BGRA surface, FFmpeg maps it as a DMA-BUF, and GPUI's Vulkan
//! device imports that and copies it on the GPU.
//!
//! Off by default: no AMD or Intel GPU to test on yet. `NYXOV_VAAPI_GPU=1`
//! turns it on.

use std::ffi::c_int;
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};
use std::sync::LazyLock;

use ash::{ext, khr, vk};
use ffmpeg_next::ffi;
use gpui_renderer_wgpu::{WgpuContext, wgpu};

use crate::media::{self, MediaError};

/// Whether the user turned the path on.
pub fn wanted() -> bool {
    static WANTED: LazyLock<bool> =
        LazyLock::new(|| std::env::var("NYXOV_VAAPI_GPU").is_ok_and(|v| v == "1"));
    *WANTED
}

// `libavutil/hwcontext_drm.h`; the bindings do not have it.
const MAX_PLANES: usize = 4;

#[repr(C)]
#[derive(Clone, Copy)]
struct Object {
    fd: c_int,
    size: usize,
    modifier: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PlaneOf {
    object: c_int,
    offset: isize,
    pitch: isize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Layer {
    fourcc: u32,
    nb_planes: c_int,
    planes: [PlaneOf; MAX_PLANES],
}

/// `AVDRMFrameDescriptor`.
#[repr(C)]
struct Descriptor {
    nb_objects: c_int,
    objects: [Object; MAX_PLANES],
    nb_layers: c_int,
    layers: [Layer; MAX_PLANES],
}

const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// Where the pixels are in the DMA-BUF `fd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Plane {
    fd: c_int,
    modifier: u64,
    offset: u64,
    pitch: u64,
}

/// The only plane of a BGRA picture that is `width` wide. More planes
/// (compression data) and other formats are an error.
fn plane(d: &Descriptor, width: u32) -> Result<Plane, String> {
    let (layer, object) = (&d.layers[0], &d.objects[0]);
    if (d.nb_objects, d.nb_layers, layer.nb_planes) != (1, 1, 1) || layer.planes[0].object != 0 {
        return Err(format!(
            "{} objects, {} layers, {} planes",
            d.nb_objects, d.nb_layers, layer.nb_planes
        ));
    }
    let known = [*b"AR24", *b"XR24"].map(u32::from_le_bytes);
    if !known.contains(&layer.fourcc) {
        return Err(format!("format {:#x}", layer.fourcc));
    }
    if object.modifier == MOD_INVALID {
        return Err("the driver does not name the memory layout".into());
    }
    let p = layer.planes[0];
    match (u64::try_from(p.offset), u64::try_from(p.pitch)) {
        (Ok(offset), Ok(pitch)) if pitch >= u64::from(width) * 4 => Ok(Plane {
            fd: object.fd,
            modifier: object.modifier,
            offset,
            pitch,
        }),
        _ => Err("bad offset or pitch".into()),
    }
}

/// A finished BGRA picture of `scale_vaapi`.
pub struct DrmFrame {
    /// The surface, for the way through memory.
    surface: *mut ffi::AVFrame,
    /// The same picture as a DMA-BUF. It keeps the surface in use.
    mapped: *mut ffi::AVFrame,
    plane: Plane,
}

// SAFETY: the frames are only read, and FFmpeg's references are thread safe.
unsafe impl Send for DrmFrame {}
unsafe impl Sync for DrmFrame {}

impl DrmFrame {
    /// Wait until the GPU wrote `f`, then move it out (`f` is left empty).
    /// On an error `f` is unchanged.
    pub fn take(f: &mut ffmpeg_next::frame::Video) -> Result<Self, String> {
        // SAFETY: `f` is a valid frame, checked to be one of VA-API. `out`
        // owns each new frame at once, so an early return frees it. A mapped
        // DRM frame has its descriptor in `data[0]`.
        unsafe {
            let f = f.as_mut_ptr();
            if (*f).format != ffi::AVPixelFormat::AV_PIX_FMT_VAAPI as c_int
                || (*f).width <= 0
                || (*f).height <= 0
            {
                return Err("not a VA-API frame".into());
            }
            let mut out = Self {
                surface: ffi::av_frame_alloc(),
                mapped: ffi::av_frame_alloc(),
                plane: Plane {
                    fd: -1,
                    modifier: 0,
                    offset: 0,
                    pitch: 0,
                },
            };
            if out.surface.is_null() || out.mapped.is_null() {
                return Err("av_frame_alloc failed".into());
            }
            (*out.mapped).format = ffi::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as c_int;
            // It waits for the GPU too.
            let rc = ffi::av_hwframe_map(out.mapped, f, ffi::AV_HWFRAME_MAP_READ as c_int);
            if rc < 0 {
                return Err(format!("av_hwframe_map: {}", ffmpeg_next::Error::from(rc)));
            }
            let d = (*out.mapped).data[0].cast::<Descriptor>();
            if d.is_null() {
                return Err("no DRM descriptor".into());
            }
            out.plane = plane(&*d, (*f).width as u32)?;
            ffi::av_frame_move_ref(out.surface, f);
            Ok(out)
        }
    }

    pub fn width(&self) -> u32 {
        // SAFETY: a valid frame.
        unsafe { (*self.surface).width as u32 }
    }

    pub fn height(&self) -> u32 {
        // SAFETY: a valid frame.
        unsafe { (*self.surface).height as u32 }
    }

    /// Tight BGRA rows in memory, for the fallback.
    pub fn download(&self) -> Result<Vec<u8>, MediaError> {
        media::download_bgra(self.surface).map(|(_, _, bgra)| bgra)
    }
}

impl Drop for DrmFrame {
    fn drop(&mut self) {
        // SAFETY: both frames belong to this value; null is allowed.
        unsafe {
            ffi::av_frame_free(&mut self.mapped);
            ffi::av_frame_free(&mut self.surface);
        }
    }
}

/// The DMA-BUF of a frame as an image on GPUI's device. The GPU must be done
/// with it before the drop, and the device must live longer.
pub(super) struct Image {
    device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    family: u32,
}

const DMA_BUF: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
/// The bytes B, G, R, A, as in the dynamic texture.
const FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;

impl Image {
    pub(super) fn import(context: &WgpuContext, frame: &DrmFrame) -> Result<Self, String> {
        let p = frame.plane;
        // SAFETY: plain Vulkan on the handles of GPUI's live device. `out`
        // owns each object as soon as it exists. The fd is open while
        // `frame` lives; Vulkan gets a copy of it.
        unsafe {
            let hal = (context.device)
                .as_hal::<wgpu::hal::api::Vulkan>()
                .ok_or("not Vulkan")?;
            for name in [
                khr::external_memory_fd::NAME,
                ext::external_memory_dma_buf::NAME,
                ext::image_drm_format_modifier::NAME,
            ] {
                if !hal.enabled_device_extensions().contains(&name) {
                    return Err(format!("no {}", name.to_string_lossy()));
                }
            }
            let instance = hal.shared_instance().raw_instance();
            importable(instance, hal.raw_physical_device(), p.modifier)?;
            let mut out = Self {
                device: hal.raw_device().clone(),
                image: vk::Image::null(),
                memory: vk::DeviceMemory::null(),
                family: hal.queue_family_index(),
            };
            let layout = [vk::SubresourceLayout {
                offset: p.offset,
                row_pitch: p.pitch,
                ..Default::default()
            }];
            let mut tiling = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                .drm_format_modifier(p.modifier)
                .plane_layouts(&layout);
            let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA_BUF);
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(FORMAT)
                .extent(extent(frame))
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(vk::ImageUsageFlags::TRANSFER_SRC)
                .push_next(&mut external)
                .push_next(&mut tiling);
            out.image = (out.device)
                .create_image(&info, None)
                .map_err(|e| format!("vkCreateImage: {e}"))?;
            let fd = BorrowedFd::borrow_raw(p.fd)
                .try_clone_to_owned()
                .map_err(|e| format!("dup: {e}"))?;
            let mut allowed = vk::MemoryFdPropertiesKHR::default();
            khr::external_memory_fd::Device::new(instance, &out.device)
                .get_memory_fd_properties(DMA_BUF, fd.as_raw_fd(), &mut allowed)
                .map_err(|e| format!("vkGetMemoryFdPropertiesKHR: {e}"))?;
            let need = out.device.get_image_memory_requirements(out.image);
            let types = need.memory_type_bits & allowed.memory_type_bits;
            if types == 0 {
                return Err("no memory type for the DMA-BUF".into());
            }
            let mut import = vk::ImportMemoryFdInfoKHR::default()
                .handle_type(DMA_BUF)
                .fd(fd.as_raw_fd());
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(out.image);
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(need.size)
                .memory_type_index(types.trailing_zeros())
                .push_next(&mut import)
                .push_next(&mut dedicated);
            out.memory = (out.device)
                .allocate_memory(&info, None)
                .map_err(|e| format!("vkAllocateMemory: {e}"))?;
            // Vulkan owns the fd now.
            let _ = fd.into_raw_fd();
            (out.device)
                .bind_image_memory(out.image, out.memory, 0)
                .map_err(|e| format!("vkBindImageMemory: {e}"))?;
            Ok(out)
        }
    }

    /// The copy of the picture into `buffer`, with rows of `pitch` bytes. A
    /// later command can read the buffer. A command buffer of its own: wgpu
    /// panics when raw commands and its own share one.
    pub(super) fn copy(
        &self,
        device: &wgpu::Device,
        buffer: &wgpu::Buffer,
        frame: &DrmFrame,
        pitch: u32,
    ) -> Result<wgpu::CommandBuffer, String> {
        let mut encoder = device.create_command_encoder(&Default::default());
        let color = vk::ImageAspectFlags::COLOR;
        let acquire = vk::ImageMemoryBarrier::default()
            .image(self.image)
            // FFmpeg waited for the writes. GENERAL keeps the pixels.
            .old_layout(vk::ImageLayout::GENERAL)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
            .dst_queue_family_index(self.family)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: color,
                level_count: 1,
                layer_count: 1,
                ..Default::default()
            });
        let region = vk::BufferImageCopy::default()
            .buffer_row_length(pitch / 4)
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: color,
                layer_count: 1,
                ..Default::default()
            })
            .image_extent(extent(frame));
        let transfer = vk::PipelineStageFlags::TRANSFER;
        let none = vk::DependencyFlags::empty();
        // SAFETY: the handles belong to the device of the encoder. The
        // buffer holds `pitch` times the height; the image is that large.
        unsafe {
            let raw = (buffer.as_hal::<wgpu::hal::api::Vulkan>())
                .ok_or("not Vulkan")?
                .raw_handle();
            let written = vk::BufferMemoryBarrier::default()
                .buffer(raw)
                .size(vk::WHOLE_SIZE)
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
            encoder.as_hal_mut::<wgpu::hal::api::Vulkan, _, _>(|e| {
                let c = e.ok_or("not Vulkan")?.raw_handle();
                let d = &self.device;
                let top = vk::PipelineStageFlags::TOP_OF_PIPE;
                d.cmd_pipeline_barrier(c, top, transfer, none, &[], &[], &[acquire]);
                let from = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
                d.cmd_copy_image_to_buffer(c, self.image, from, raw, &[region]);
                d.cmd_pipeline_barrier(c, transfer, transfer, none, &[], &[written], &[]);
                Ok::<_, String>(())
            })?;
        }
        Ok(encoder.finish())
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: the owner waits for the GPU first. Null handles are fine.
        unsafe {
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

fn extent(f: &DrmFrame) -> vk::Extent3D {
    vk::Extent3D {
        width: f.width(),
        height: f.height(),
        depth: 1,
    }
}

/// Ask the driver if it can copy from an imported DMA-BUF of `modifier`.
///
/// # Safety
/// `gpu` must be a physical device of `instance`.
unsafe fn importable(
    instance: &ash::Instance,
    gpu: vk::PhysicalDevice,
    modifier: u64,
) -> Result<(), String> {
    let mut tiling = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
        .drm_format_modifier(modifier)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(DMA_BUF);
    let info = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(FORMAT)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::TRANSFER_SRC)
        .push_next(&mut external)
        .push_next(&mut tiling);
    let mut features = vk::ExternalImageFormatProperties::default();
    let mut out = vk::ImageFormatProperties2::default().push_next(&mut features);
    // SAFETY: valid handles from the caller; the structs live here.
    unsafe { instance.get_physical_device_image_format_properties2(gpu, &info, &mut out) }
        .map_err(|e| format!("modifier {modifier:#x}: {e}"))?;
    (features.external_memory_properties.external_memory_features)
        .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
        .then_some(())
        .ok_or_else(|| format!("modifier {modifier:#x} cannot be imported"))
}

// The layout of the C struct on 64 bit.
const _: () = assert!(size_of::<Descriptor>() == 528);

#[cfg(test)]
mod tests {
    use super::*;

    fn bgra(fourcc: &[u8; 4], modifier: u64, pitch: isize) -> Descriptor {
        let object = Object {
            fd: 7,
            size: 0,
            modifier,
        };
        let one = PlaneOf {
            object: 0,
            offset: 256,
            pitch,
        };
        let layer = Layer {
            fourcc: u32::from_le_bytes(*fourcc),
            nb_planes: 1,
            planes: [one; MAX_PLANES],
        };
        Descriptor {
            nb_objects: 1,
            objects: [object; MAX_PLANES],
            nb_layers: 1,
            layers: [layer; MAX_PLANES],
        }
    }

    #[test]
    fn only_one_plane_of_bgra_is_taken() {
        let want = Plane {
            fd: 7,
            modifier: 5,
            offset: 256,
            pitch: 512,
        };
        assert_eq!(plane(&bgra(b"AR24", 5, 512), 100), Ok(want));
        assert_eq!(plane(&bgra(b"XR24", 5, 512), 128), Ok(want));
        // Red and blue swapped, a short row, no layout.
        assert!(plane(&bgra(b"AB24", 5, 512), 100).is_err());
        assert!(plane(&bgra(b"AR24", 5, 512), 129).is_err());
        assert!(plane(&bgra(b"AR24", 5, -512), 100).is_err());
        assert!(plane(&bgra(b"AR24", MOD_INVALID, 512), 100).is_err());
        // Compression data in a second plane or buffer.
        let mut d = bgra(b"AR24", 5, 512);
        d.layers[0].nb_planes = 2;
        assert!(plane(&d, 100).is_err());
        let mut d = bgra(b"AR24", 5, 512);
        d.nb_objects = 2;
        assert!(plane(&d, 100).is_err());
    }
}
