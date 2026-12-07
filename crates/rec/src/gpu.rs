//! Vulkan context of luneo-rec: the compositor's device with a graphics queue (conversion) and
//! a video encode queue, capture images exported as dmabuf, and the BGRA → NV12 compute pass.
//!
//! Frame flow: the compositor writes a capture image (implicit fence exported from the dmabuf
//! as a sync file), the graphics queue converts it into a storage buffer and copies that into
//! the encoder's NV12 input image, the encode queue (encode.rs) turns it into H.264.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use ash::{ext, khr, vk};

/// DRM fourcc codes the capture accepts (both map to B8G8R8A8 in memory).
pub const DRM_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
pub const DRM_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
pub const CAPTURE_FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;
pub const NV12: vk::Format = vk::Format::G8_B8R8_2PLANE_420_UNORM;

pub struct Gpu {
    _entry: ash::Entry,
    pub instance: ash::Instance,
    pub pdev: vk::PhysicalDevice,
    pub device: ash::Device,
    pub queue: vk::Queue,
    pub qfam: u32,
    pub enc_queue: vk::Queue,
    pub enc_qfam: u32,
    pub pool: vk::CommandPool,
    pub enc_pool: vk::CommandPool,
    mem_fd: khr::external_memory_fd::Device,
    pub sem_fd: khr::external_semaphore_fd::Device,
    drm_mod: ext::image_drm_format_modifier::Device,
    pub mem_props: vk::PhysicalDeviceMemoryProperties,
    pub vq_inst: khr::video_queue::Instance,
    pub vq: khr::video_queue::Device,
    pub venc: khr::video_encode_queue::Device,
    // Conversion pipeline.
    sampler: vk::Sampler,
    set_layout: vk::DescriptorSetLayout,
    dpool: vk::DescriptorPool,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    /// Webcam texture (a 2×2 placeholder without a camera), bound in every capture's set.
    cam: CamTex,
}

/// The webcam picture: sampled by the conversion, filled from a mapped staging buffer.
pub struct CamTex {
    pub w: u32,
    pub h: u32,
    image: vk::Image,
    view: vk::ImageView,
    mem: vk::DeviceMemory,
    staging: vk::Buffer,
    staging_mem: vk::DeviceMemory,
    mapped: *mut u8,
    /// Staging holds a frame not yet copied.
    dirty: bool,
    /// The image was filled once (layout SHADER_READ_ONLY).
    ready: bool,
}

/// Where and how the webcam goes into the frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct CamDraw {
    /// Frame pixels: x, y, w, h.
    pub rect: [f32; 4],
    /// Texture part to show (normalised u0 v0 u1 v1; crops to the rect's aspect).
    pub uv: [f32; 4],
    pub radius: f32,
    /// Border colour (straight RGB 0..1) and width in frame pixels.
    pub border: [f32; 4],
}

pub fn vkerr(r: vk::Result) -> String {
    r.to_string()
}

fn dev_major_minor(dev: u64) -> (i64, i64) {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    (major as i64, minor as i64)
}

/// A capture target: exported as dmabuf for the compositor, sampled by the conversion.
pub struct CaptureImage {
    pub w: u32,
    pub h: u32,
    image: vk::Image,
    view: vk::ImageView,
    mem: vk::DeviceMemory,
    set: vk::DescriptorSet,
    /// The dmabuf (kept for the implicit fence export) and its planes (offset, stride).
    pub dmabuf: Option<OwnedFd>,
    pub planes: Vec<(u32, u32)>,
    pub modifier: u64,
    /// Layout the last conversion left it in.
    used: bool,
}

/// What the conversion writes into: NV12 storage buffer → encoder input image. Without an
/// image (readback for an outside encoder) the buffer is host-visible and mapped at `host`.
pub struct Nv12 {
    pub w: u32,
    pub h: u32,
    host: *const u8,
    host_coherent: bool,
    buf: vk::Buffer,
    buf_mem: vk::DeviceMemory,
    pub image: vk::Image,
    pub view: vk::ImageView,
    image_mem: vk::DeviceMemory,
    cmd: vk::CommandBuffer,
    /// Binary semaphore for the capture's implicit fence.
    fence_sem: vk::Semaphore,
}

#[repr(C)]
struct Push {
    src: [f32; 4],
    dst: [f32; 4],
    cam: [f32; 4],
    cam_uv: [f32; 4],
    border: [f32; 4],
    size: [u32; 2],
    cam_r: f32,
    cam_on: u32,
}

impl Gpu {
    /// Opens the device `main_device` (dev_t from the capture session) or, without one, the
    /// first device with an encode queue for `codec`. `codec` None: no Vulkan Video at all, the
    /// conversion only (frames are read back for an encoder outside Vulkan).
    pub fn new(main_device: Option<u64>, codec: Option<crate::encode::Codec>) -> Result<Gpu, String> {
        use crate::encode::Codec;
        let (codec_ext, codec_label) = match codec {
            Some(Codec::H264) => (Some(khr::video_encode_h264::NAME), "H.264"),
            Some(Codec::H265) => (Some(khr::video_encode_h265::NAME), "H.265"),
            None => (None, "the conversion"),
        };
        unsafe {
            // Safe: called before any other thread exists (see luneo-render: lavapipe maps LLVM).
            if std::env::var_os("VK_LOADER_DRIVERS_SELECT").is_none()
                && std::env::var_os("VK_LOADER_DRIVERS_DISABLE").is_none()
            {
                std::env::set_var("VK_LOADER_DRIVERS_DISABLE", "*lvp*");
            }
            let entry = ash::Entry::load().map_err(|err| err.to_string())?;
            let app = vk::ApplicationInfo::default().application_name(c"luneo-rec").api_version(vk::API_VERSION_1_3);
            let instance =
                entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None).map_err(vkerr)?;

            let mut pick = None;
            for pdev in instance.enumerate_physical_devices().map_err(vkerr)? {
                let exts = instance.enumerate_device_extension_properties(pdev).map_err(vkerr)?;
                let has = |n: &std::ffi::CStr| exts.iter().any(|x| x.extension_name_as_c_str() == Ok(n));
                if codec_ext.is_some_and(|e| !has(e)) || !has(ext::physical_device_drm::NAME) {
                    continue;
                }
                if let Some(dev) = main_device {
                    let (maj, min) = dev_major_minor(dev);
                    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
                    let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
                    instance.get_physical_device_properties2(pdev, &mut p2);
                    let hit = (drm.has_render != 0 && (drm.render_major, drm.render_minor) == (maj, min))
                        || (drm.has_primary != 0 && (drm.primary_major, drm.primary_minor) == (maj, min));
                    if !hit {
                        continue;
                    }
                }
                pick = Some(pdev);
                break;
            }
            let pdev = pick.ok_or_else(|| match codec_ext {
                Some(e) => format!("no Vulkan device with {codec_label} video encode ({})", e.to_string_lossy()),
                None => "no Vulkan device for the capture".into(),
            })?;

            // Queue families: graphics for the conversion, one with H.264 encode.
            let n = instance.get_physical_device_queue_family_properties2_len(pdev);
            let mut vprops = vec![vk::QueueFamilyVideoPropertiesKHR::default(); n];
            let mut props: Vec<vk::QueueFamilyProperties2> = vprops
                .iter_mut()
                .map(|v| vk::QueueFamilyProperties2::default().push_next(v))
                .collect();
            instance.get_physical_device_queue_family_properties2(pdev, &mut props);
            let flags: Vec<vk::QueueFlags> = props.iter().map(|p| p.queue_family_properties.queue_flags).collect();
            drop(props);
            let qfam = flags.iter().position(|f| f.contains(vk::QueueFlags::GRAPHICS)).ok_or("no graphics queue")? as u32;
            let enc_qfam = match codec {
                Some(codec) => (0..n)
                    .find(|&i| {
                        flags[i].contains(vk::QueueFlags::VIDEO_ENCODE_KHR)
                            && vprops[i].video_codec_operations.contains(codec.op())
                    })
                    .ok_or_else(|| format!("no queue family with {codec_label} encode"))? as u32,
                None => qfam,
            };

            let prio = [1.0];
            let qinfo_all = [
                vk::DeviceQueueCreateInfo::default().queue_family_index(qfam).queue_priorities(&prio),
                vk::DeviceQueueCreateInfo::default().queue_family_index(enc_qfam).queue_priorities(&prio),
            ];
            let qinfo = if enc_qfam == qfam { &qinfo_all[..1] } else { &qinfo_all[..] };
            let mut ext_names = vec![
                khr::external_memory_fd::NAME.as_ptr(),
                ext::external_memory_dma_buf::NAME.as_ptr(),
                ext::image_drm_format_modifier::NAME.as_ptr(),
                khr::external_semaphore_fd::NAME.as_ptr(),
                ext::queue_family_foreign::NAME.as_ptr(),
            ];
            if let Some(e) = codec_ext {
                ext_names.extend([khr::video_queue::NAME.as_ptr(), khr::video_encode_queue::NAME.as_ptr(), e.as_ptr()]);
            }
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default().synchronization2(true);
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(true);
            let dinfo = vk::DeviceCreateInfo::default()
                .queue_create_infos(qinfo)
                .enabled_extension_names(&ext_names)
                .push_next(&mut f13)
                .push_next(&mut f12);
            let device = instance.create_device(pdev, &dinfo, None).map_err(vkerr)?;
            let queue = device.get_device_queue(qfam, 0);
            let enc_queue = device.get_device_queue(enc_qfam, 0);
            let mk_pool = |fam| {
                device.create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .queue_family_index(fam)
                        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                    None,
                )
            };
            let pool = mk_pool(qfam).map_err(vkerr)?;
            let enc_pool = if enc_qfam == qfam && codec.is_none() { pool } else { mk_pool(enc_qfam).map_err(vkerr)? };

            let mut gpu = Gpu {
                mem_fd: khr::external_memory_fd::Device::new(&instance, &device),
                sem_fd: khr::external_semaphore_fd::Device::new(&instance, &device),
                drm_mod: ext::image_drm_format_modifier::Device::new(&instance, &device),
                mem_props: instance.get_physical_device_memory_properties(pdev),
                vq_inst: khr::video_queue::Instance::new(&entry, &instance),
                vq: khr::video_queue::Device::new(&instance, &device),
                venc: khr::video_encode_queue::Device::new(&instance, &device),
                _entry: entry,
                instance,
                pdev,
                device,
                queue,
                qfam,
                enc_queue,
                enc_qfam,
                pool,
                enc_pool,
                sampler: vk::Sampler::null(),
                set_layout: vk::DescriptorSetLayout::null(),
                dpool: vk::DescriptorPool::null(),
                layout: vk::PipelineLayout::null(),
                pipeline: vk::Pipeline::null(),
                cam: CamTex {
                    w: 0,
                    h: 0,
                    image: vk::Image::null(),
                    view: vk::ImageView::null(),
                    mem: vk::DeviceMemory::null(),
                    staging: vk::Buffer::null(),
                    staging_mem: vk::DeviceMemory::null(),
                    mapped: std::ptr::null_mut(),
                    dirty: false,
                    ready: false,
                },
            };
            gpu.create_pipeline()?;
            gpu.cam = gpu.create_cam(2, 2)?;
            Ok(gpu)
        }
    }

    /// First memory type in `bits` with `required`, preferring `preferred` (first plain match,
    /// never "the last DEVICE_LOCAL": on radv those are device-coherent types).
    pub fn memory_type(&self, bits: u32, required: vk::MemoryPropertyFlags, preferred: vk::MemoryPropertyFlags) -> Option<u32> {
        let types = &self.mem_props.memory_types[..self.mem_props.memory_type_count as usize];
        let ok = |i: usize, f: vk::MemoryPropertyFlags| {
            bits & (1 << i) != 0
                && types[i].property_flags.contains(f)
                && !types[i].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_COHERENT_AMD)
        };
        (0..types.len())
            .find(|&i| ok(i, required | preferred))
            .or_else(|| (0..types.len()).find(|&i| ok(i, required)))
            .map(|i| i as u32)
    }

    pub fn alloc(&self, req: vk::MemoryRequirements, required: vk::MemoryPropertyFlags, preferred: vk::MemoryPropertyFlags) -> Result<vk::DeviceMemory, String> {
        let t = self.memory_type(req.memory_type_bits, required, preferred).ok_or("no memory type")?;
        unsafe {
            self.device
                .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(t), None)
                .map_err(vkerr)
        }
    }

    fn create_pipeline(&mut self) -> Result<(), String> {
        unsafe {
            let d = &self.device;
            self.sampler = d
                .create_sampler(
                    &vk::SamplerCreateInfo::default()
                        .mag_filter(vk::Filter::LINEAR)
                        .min_filter(vk::Filter::LINEAR)
                        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                    None,
                )
                .map_err(vkerr)?;
            let bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(2)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
            ];
            self.set_layout = d
                .create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None)
                .map_err(vkerr)?;
            let sizes = [
                vk::DescriptorPoolSize { ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER, descriptor_count: 16 },
                vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_BUFFER, descriptor_count: 8 },
            ];
            self.dpool = d
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                        .max_sets(8)
                        .pool_sizes(&sizes),
                    None,
                )
                .map_err(vkerr)?;
            let ranges = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
                .size(std::mem::size_of::<Push>() as u32)];
            let layouts = [self.set_layout];
            self.layout = d
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts).push_constant_ranges(&ranges),
                    None,
                )
                .map_err(vkerr)?;
            let spv = include_bytes!(concat!(env!("OUT_DIR"), "/convert.comp.spv"));
            let code: Vec<u32> = spv.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
            let module =
                d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None).map_err(vkerr)?;
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(module)
                .name(c"main");
            let info = [vk::ComputePipelineCreateInfo::default().stage(stage).layout(self.layout)];
            let p = d.create_compute_pipelines(vk::PipelineCache::null(), &info, None);
            d.destroy_shader_module(module, None);
            self.pipeline = p.map_err(|(_, r)| vkerr(r))?[0];
            Ok(())
        }
    }

    /// Modifiers of `CAPTURE_FORMAT` that can be sampled and exported at `w`×`h`, among `offered`.
    pub fn usable_modifiers(&self, offered: &[u64], w: u32, h: u32) -> Vec<u64> {
        unsafe {
            let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
            let mut fp = vk::FormatProperties2::default().push_next(&mut list);
            self.instance.get_physical_device_format_properties2(self.pdev, CAPTURE_FORMAT, &mut fp);
            let mut props = vec![vk::DrmFormatModifierPropertiesEXT::default(); list.drm_format_modifier_count as usize];
            list.p_drm_format_modifier_properties = props.as_mut_ptr();
            let mut fp = vk::FormatProperties2::default().push_next(&mut list);
            self.instance.get_physical_device_format_properties2(self.pdev, CAPTURE_FORMAT, &mut fp);
            props
                .iter()
                .filter(|p| offered.contains(&p.drm_format_modifier))
                .filter(|p| p.drm_format_modifier_tiling_features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE))
                .filter(|p| {
                    let mut drm_info = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
                        .drm_format_modifier(p.drm_format_modifier)
                        .sharing_mode(vk::SharingMode::EXCLUSIVE);
                    let mut ext_info = vk::PhysicalDeviceExternalImageFormatInfo::default()
                        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
                    let info = vk::PhysicalDeviceImageFormatInfo2::default()
                        .format(CAPTURE_FORMAT)
                        .ty(vk::ImageType::TYPE_2D)
                        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                        .usage(vk::ImageUsageFlags::SAMPLED)
                        .push_next(&mut drm_info)
                        .push_next(&mut ext_info);
                    let mut ext_props = vk::ExternalImageFormatProperties::default();
                    let mut out = vk::ImageFormatProperties2::default().push_next(&mut ext_props);
                    let ok = self.instance.get_physical_device_image_format_properties2(self.pdev, &info, &mut out).is_ok();
                    let max = out.image_format_properties.max_extent;
                    ok && max.width >= w
                        && max.height >= h
                        && ext_props
                            .external_memory_properties
                            .external_memory_features
                            .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
                })
                .map(|p| p.drm_format_modifier)
                .collect()
        }
    }

    fn plane_count(&self, modifier: u64) -> Option<u32> {
        unsafe {
            let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
            let mut fp = vk::FormatProperties2::default().push_next(&mut list);
            self.instance.get_physical_device_format_properties2(self.pdev, CAPTURE_FORMAT, &mut fp);
            let mut props = vec![vk::DrmFormatModifierPropertiesEXT::default(); list.drm_format_modifier_count as usize];
            list.p_drm_format_modifier_properties = props.as_mut_ptr();
            let mut fp = vk::FormatProperties2::default().push_next(&mut list);
            self.instance.get_physical_device_format_properties2(self.pdev, CAPTURE_FORMAT, &mut fp);
            props.iter().find(|p| p.drm_format_modifier == modifier).map(|p| p.drm_format_modifier_plane_count)
        }
    }

    /// A capture image: exported as dmabuf with one of `modifiers`, or (empty list) a plain
    /// optimal image filled by [`Gpu::upload`] (test pattern).
    pub fn capture_image(&self, w: u32, h: u32, modifiers: &[u64], nv12: &Nv12) -> Result<CaptureImage, String> {
        unsafe {
            let d = &self.device;
            let export = !modifiers.is_empty();
            let mut mod_list = vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(modifiers);
            let mut ext_mem =
                vk::ExternalMemoryImageCreateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(CAPTURE_FORMAT)
                .extent(vk::Extent3D { width: w, height: h, depth: 1 })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            if export {
                info = info
                    .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                    .usage(vk::ImageUsageFlags::SAMPLED)
                    .push_next(&mut mod_list)
                    .push_next(&mut ext_mem);
            } else {
                info = info
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST);
            }
            let image = d.create_image(&info, None).map_err(vkerr)?;
            let req = d.get_image_memory_requirements(image);
            let t = self
                .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::empty(), vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .ok_or("no memory type")?;
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let mut exp = vk::ExportMemoryAllocateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut alloc = vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(t);
            if export {
                alloc = alloc.push_next(&mut dedicated).push_next(&mut exp);
            }
            let mem = d.allocate_memory(&alloc, None).map_err(vkerr)?;
            d.bind_image_memory(image, mem, 0).map_err(vkerr)?;

            let (mut dmabuf, mut planes, mut modifier) = (None, Vec::new(), 0);
            if export {
                let mut mp = vk::ImageDrmFormatModifierPropertiesEXT::default();
                self.drm_mod.get_image_drm_format_modifier_properties(image, &mut mp).map_err(vkerr)?;
                modifier = mp.drm_format_modifier;
                let count = self.plane_count(modifier).ok_or("modifier without properties")?;
                let fd = self
                    .mem_fd
                    .get_memory_fd(
                        &vk::MemoryGetFdInfoKHR::default()
                            .memory(mem)
                            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT),
                    )
                    .map_err(vkerr)?;
                dmabuf = Some(OwnedFd::from_raw_fd(fd));
                let aspects = [
                    vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
                    vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
                    vk::ImageAspectFlags::MEMORY_PLANE_2_EXT,
                    vk::ImageAspectFlags::MEMORY_PLANE_3_EXT,
                ];
                for a in aspects.iter().take(count as usize) {
                    let l = d.get_image_subresource_layout(
                        image,
                        vk::ImageSubresource { aspect_mask: *a, mip_level: 0, array_layer: 0 },
                    );
                    planes.push((l.offset as u32, l.row_pitch as u32));
                }
            }
            let view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(CAPTURE_FORMAT)
                        .subresource_range(color_range()),
                    None,
                )
                .map_err(vkerr)?;
            let layouts = [self.set_layout];
            let set = d
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default().descriptor_pool(self.dpool).set_layouts(&layouts),
                )
                .map_err(vkerr)?[0];
            let img_info = [vk::DescriptorImageInfo::default()
                .sampler(self.sampler)
                .image_view(view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let buf_info = [vk::DescriptorBufferInfo::default().buffer(nv12.buf).offset(0).range(vk::WHOLE_SIZE)];
            let cam_info = [vk::DescriptorImageInfo::default()
                .sampler(self.sampler)
                .image_view(self.cam.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(2)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&cam_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&img_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&buf_info),
            ];
            d.update_descriptor_sets(&writes, &[]);
            Ok(CaptureImage { w, h, image, view, mem, set, dmabuf, planes, modifier, used: false })
        }
    }

    pub fn destroy_capture(&self, c: CaptureImage) {
        unsafe {
            let d = &self.device;
            let _ = d.free_descriptor_sets(self.dpool, &[c.set]);
            d.destroy_image_view(c.view, None);
            d.destroy_image(c.image, None);
            d.free_memory(c.mem, None);
        }
    }

    /// Fills a test-pattern capture image with BGRA pixels (blocking).
    pub fn upload(&self, c: &mut CaptureImage, px: &[u8]) -> Result<(), String> {
        unsafe {
            let d = &self.device;
            let buf = d
                .create_buffer(
                    &vk::BufferCreateInfo::default().size(px.len() as u64).usage(vk::BufferUsageFlags::TRANSFER_SRC),
                    None,
                )
                .map_err(vkerr)?;
            let mem = self.alloc(
                d.get_buffer_memory_requirements(buf),
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                vk::MemoryPropertyFlags::empty(),
            )?;
            d.bind_buffer_memory(buf, mem, 0).map_err(vkerr)?;
            let p = d.map_memory(mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(vkerr)?;
            std::ptr::copy_nonoverlapping(px.as_ptr(), p as *mut u8, px.len());
            d.unmap_memory(mem);
            let cmd = self.one_shot_begin()?;
            barrier(d, cmd, c.image, color_range(), vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, None);
            let region = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
                .image_extent(vk::Extent3D { width: c.w, height: c.h, depth: 1 });
            d.cmd_copy_buffer_to_image(cmd, buf, c.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[region]);
            barrier(
                d,
                cmd,
                c.image,
                color_range(),
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                None,
            );
            self.one_shot_end(cmd)?;
            d.destroy_buffer(buf, None);
            d.free_memory(mem, None);
            c.used = true;
            Ok(())
        }
    }

    fn one_shot_begin(&self) -> Result<vk::CommandBuffer, String> {
        unsafe {
            let cmd = self
                .device
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default().command_pool(self.pool).command_buffer_count(1),
                )
                .map_err(vkerr)?[0];
            self.device
                .begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(vkerr)?;
            Ok(cmd)
        }
    }

    fn one_shot_end(&self, cmd: vk::CommandBuffer) -> Result<(), String> {
        unsafe {
            let d = &self.device;
            d.end_command_buffer(cmd).map_err(vkerr)?;
            let cmds = [cmd];
            d.queue_submit(self.queue, &[vk::SubmitInfo::default().command_buffers(&cmds)], vk::Fence::null())
                .map_err(vkerr)?;
            d.queue_wait_idle(self.queue).map_err(vkerr)?;
            d.free_command_buffers(self.pool, &cmds);
            Ok(())
        }
    }

    /// The NV12 conversion target for a `w`×`h` frame (both multiples of 16), with the
    /// encoder's input image (`profiles` = the encode profile list for its create info).
    pub fn nv12(&self, w: u32, h: u32, profiles: &mut vk::VideoProfileListInfoKHR) -> Result<Nv12, String> {
        unsafe {
            let d = &self.device;
            let size = (w * h * 3 / 2) as u64;
            let buf = d
                .create_buffer(
                    &vk::BufferCreateInfo::default()
                        .size(size)
                        .usage(vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC),
                    None,
                )
                .map_err(vkerr)?;
            let buf_mem = self.alloc(
                d.get_buffer_memory_requirements(buf),
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
                vk::MemoryPropertyFlags::empty(),
            )?;
            d.bind_buffer_memory(buf, buf_mem, 0).map_err(vkerr)?;

            let fams = [self.qfam, self.enc_qfam];
            let mut info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(NV12)
                .extent(vk::Extent3D { width: w, height: h, depth: 1 })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::VIDEO_ENCODE_SRC_KHR | vk::ImageUsageFlags::TRANSFER_DST)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .push_next(profiles);
            info = if self.qfam != self.enc_qfam {
                info.sharing_mode(vk::SharingMode::CONCURRENT).queue_family_indices(&fams)
            } else {
                info.sharing_mode(vk::SharingMode::EXCLUSIVE)
            };
            let image = d.create_image(&info, None).map_err(vkerr)?;
            let image_mem = self.alloc(
                d.get_image_memory_requirements(image),
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
                vk::MemoryPropertyFlags::empty(),
            )?;
            d.bind_image_memory(image, image_mem, 0).map_err(vkerr)?;
            let view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(NV12)
                        .subresource_range(color_range()),
                    None,
                )
                .map_err(vkerr)?;
            let cmd = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default().command_pool(self.pool).command_buffer_count(1),
                )
                .map_err(vkerr)?[0];
            let fence_sem = d.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).map_err(vkerr)?;
            Ok(Nv12 { w, h, host: std::ptr::null(), host_coherent: true, buf, buf_mem, image, view, image_mem, cmd, fence_sem })
        }
    }

    /// The NV12 conversion target without an encoder image: a host-visible buffer the CPU
    /// reads after the conversion ([`Gpu::read_nv12`]).
    pub fn nv12_host(&self, w: u32, h: u32) -> Result<Nv12, String> {
        unsafe {
            let d = &self.device;
            let size = (w * h * 3 / 2) as u64;
            let buf = d
                .create_buffer(&vk::BufferCreateInfo::default().size(size).usage(vk::BufferUsageFlags::STORAGE_BUFFER), None)
                .map_err(vkerr)?;
            let req = d.get_buffer_memory_requirements(buf);
            // Cached: the CPU reads every byte (uncached device memory reads crawl).
            let t = self
                .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::HOST_VISIBLE, vk::MemoryPropertyFlags::HOST_CACHED)
                .ok_or("no host-visible memory for the readback")?;
            let host_coherent = self.mem_props.memory_types[t as usize].property_flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT);
            let buf_mem = d
                .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(t), None)
                .map_err(vkerr)?;
            d.bind_buffer_memory(buf, buf_mem, 0).map_err(vkerr)?;
            let host = d.map_memory(buf_mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(vkerr)? as *const u8;
            let cmd = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default().command_pool(self.pool).command_buffer_count(1),
                )
                .map_err(vkerr)?[0];
            let fence_sem = d.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).map_err(vkerr)?;
            Ok(Nv12 {
                w,
                h,
                host,
                host_coherent,
                buf,
                buf_mem,
                image: vk::Image::null(),
                view: vk::ImageView::null(),
                image_mem: vk::DeviceMemory::null(),
                cmd,
                fence_sem,
            })
        }
    }

    /// The converted frame of a host NV12 target (Y plane, then interleaved UV); call after the
    /// conversion's timeline value was reached.
    pub fn read_nv12<'a>(&self, n: &'a Nv12) -> Result<&'a [u8], String> {
        if n.host.is_null() {
            return Err("NV12 target is not host-visible".into());
        }
        unsafe {
            if !n.host_coherent {
                let r = [vk::MappedMemoryRange::default().memory(n.buf_mem).offset(0).size(vk::WHOLE_SIZE)];
                self.device.invalidate_mapped_memory_ranges(&r).map_err(vkerr)?;
            }
            Ok(std::slice::from_raw_parts(n.host, (n.w * n.h * 3 / 2) as usize))
        }
    }

    /// Records and submits the conversion of `c` (region `src` in its pixels) into `dst` of the
    /// NV12 frame; signals `timeline` = `value` when the encoder may read the input image.
    /// `fence` is the capture's implicit-fence sync file, if any.
    #[allow(clippy::too_many_arguments)]
    pub fn convert(
        &mut self,
        c: &mut CaptureImage,
        src: [f32; 4],
        dst: [f32; 4],
        cam: Option<CamDraw>,
        n: &Nv12,
        fence: Option<OwnedFd>,
        timeline: vk::Semaphore,
        value: u64,
    ) -> Result<(), String> {
        unsafe {
            let d = &self.device;
            let cmd = n.cmd;
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty()).map_err(vkerr)?;
            d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
                .map_err(vkerr)?;
            // A new webcam frame: staging → texture (the previous conversion has finished:
            // the caller waits for the encode before reusing the command buffer).
            let cam_ok = cam.is_some() && (self.cam.ready || self.cam.dirty);
            if cam.is_some() && self.cam.dirty {
                let t = &mut self.cam;
                let old = if t.ready { vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL } else { vk::ImageLayout::UNDEFINED };
                barrier(d, cmd, t.image, color_range(), old, vk::ImageLayout::TRANSFER_DST_OPTIMAL, None);
                let region = vk::BufferImageCopy::default()
                    .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
                    .image_extent(vk::Extent3D { width: t.w, height: t.h, depth: 1 });
                d.cmd_copy_buffer_to_image(cmd, t.staging, t.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[region]);
                barrier(d, cmd, t.image, color_range(), vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, None);
                t.dirty = false;
                t.ready = true;
            }
            if c.dmabuf.is_some() {
                // Acquire from the compositor (foreign queue), contents defined.
                let b = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::NONE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                    .dst_queue_family_index(self.qfam)
                    .image(c.image)
                    .subresource_range(color_range())];
                d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&b));
            }
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipeline);
            d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, self.layout, 0, &[c.set], &[]);
            let cd = cam.unwrap_or_default();
            let push = Push {
                src: [src[0] / c.w as f32, src[1] / c.h as f32, src[2] / c.w as f32, src[3] / c.h as f32],
                dst,
                cam: cd.rect,
                cam_uv: cd.uv,
                border: cd.border,
                size: [n.w, n.h],
                cam_r: cd.radius,
                cam_on: cam_ok as u32,
            };
            let bytes = std::slice::from_raw_parts(&push as *const Push as *const u8, std::mem::size_of::<Push>());
            d.cmd_push_constants(cmd, self.layout, vk::ShaderStageFlags::COMPUTE, 0, bytes);
            d.cmd_dispatch(cmd, (n.w / 4).div_ceil(8), (n.h / 2).div_ceil(8), 1);
            if n.image == vk::Image::null() {
                // Readback: the buffer goes to the host; the capture back to the compositor.
                let bb = [vk::BufferMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)
                    .buffer(n.buf)
                    .size(vk::WHOLE_SIZE)];
                let mut deps = vec![];
                if c.dmabuf.is_some() {
                    deps.push(
                        vk::ImageMemoryBarrier2::default()
                            .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                            .src_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                            .dst_stage_mask(vk::PipelineStageFlags2::NONE)
                            .old_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_queue_family_index(self.qfam)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                            .image(c.image)
                            .subresource_range(color_range()),
                    );
                }
                d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().buffer_memory_barriers(&bb).image_memory_barriers(&deps));
                d.end_command_buffer(cmd).map_err(vkerr)?;
                return self.submit_convert(c, n, cmd, fence, timeline, value);
            }
            // Buffer → NV12 planes.
            let bb = [vk::BufferMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                .buffer(n.buf)
                .size(vk::WHOLE_SIZE)];
            let ib = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::NONE)
                .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(n.image)
                .subresource_range(color_range())];
            d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().buffer_memory_barriers(&bb).image_memory_barriers(&ib));
            let regions = [
                vk::BufferImageCopy::default()
                    .buffer_offset(0)
                    .buffer_row_length(n.w)
                    .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::PLANE_0).layer_count(1))
                    .image_extent(vk::Extent3D { width: n.w, height: n.h, depth: 1 }),
                vk::BufferImageCopy::default()
                    .buffer_offset((n.w * n.h) as u64)
                    .buffer_row_length(n.w / 2)
                    .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::PLANE_1).layer_count(1))
                    .image_extent(vk::Extent3D { width: n.w / 2, height: n.h / 2, depth: 1 }),
            ];
            d.cmd_copy_buffer_to_image(cmd, n.buf, n.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &regions);
            let ib = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COPY)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::NONE)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::VIDEO_ENCODE_SRC_KHR)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(n.image)
                .subresource_range(color_range())];
            let mut deps = vec![];
            if c.dmabuf.is_some() {
                // Release back to the compositor.
                deps.push(
                    vk::ImageMemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .src_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                        .dst_stage_mask(vk::PipelineStageFlags2::NONE)
                        .old_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .src_queue_family_index(self.qfam)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                        .image(c.image)
                        .subresource_range(color_range()),
                );
            }
            deps.push(ib[0]);
            d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&deps));
            d.end_command_buffer(cmd).map_err(vkerr)?;
            self.submit_convert(c, n, cmd, fence, timeline, value)
        }
    }

    /// Submits a recorded conversion: waits for the capture's fence, signals `timeline`.
    fn submit_convert(
        &mut self,
        c: &mut CaptureImage,
        n: &Nv12,
        cmd: vk::CommandBuffer,
        fence: Option<OwnedFd>,
        timeline: vk::Semaphore,
        value: u64,
    ) -> Result<(), String> {
        unsafe {
            let d = &self.device;
            let mut waits = Vec::new();
            if let Some(f) = fence {
                self.sem_fd
                    .import_semaphore_fd(
                        &vk::ImportSemaphoreFdInfoKHR::default()
                            .semaphore(n.fence_sem)
                            .flags(vk::SemaphoreImportFlags::TEMPORARY)
                            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
                            .fd(f.as_raw_fd()),
                    )
                    .map_err(vkerr)?;
                // The import took ownership of the fd.
                std::mem::forget(f);
                waits.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(n.fence_sem)
                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                );
            }
            let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            let signals = [vk::SemaphoreSubmitInfo::default()
                .semaphore(timeline)
                .value(value)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let submit = vk::SubmitInfo2::default()
                .wait_semaphore_infos(&waits)
                .command_buffer_infos(&cmds)
                .signal_semaphore_infos(&signals);
            d.queue_submit2(self.queue, &[submit], vk::Fence::null()).map_err(vkerr)?;
            c.used = true;
            Ok(())
        }
    }

    pub fn destroy_nv12(&self, n: Nv12) {
        unsafe {
            let d = &self.device;
            d.destroy_semaphore(n.fence_sem, None);
            d.free_command_buffers(self.pool, &[n.cmd]);
            d.destroy_image_view(n.view, None);
            d.destroy_image(n.image, None);
            d.free_memory(n.image_mem, None);
            if !n.host.is_null() {
                d.unmap_memory(n.buf_mem);
            }
            d.destroy_buffer(n.buf, None);
            d.free_memory(n.buf_mem, None);
        }
    }

    pub fn wait_idle(&self) {
        unsafe {
            let _ = self.device.device_wait_idle();
        }
    }
}

impl Gpu {
    /// A webcam texture of `w`×`h` with its mapped staging buffer.
    fn create_cam(&self, w: u32, h: u32) -> Result<CamTex, String> {
        unsafe {
            let d = &self.device;
            let image = d
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(vk::Format::R8G8B8A8_UNORM)
                        .extent(vk::Extent3D { width: w, height: h, depth: 1 })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
                        .sharing_mode(vk::SharingMode::EXCLUSIVE)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .map_err(vkerr)?;
            let mem = self.alloc(d.get_image_memory_requirements(image), vk::MemoryPropertyFlags::empty(), vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
            d.bind_image_memory(image, mem, 0).map_err(vkerr)?;
            let view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(vk::Format::R8G8B8A8_UNORM)
                        .subresource_range(color_range()),
                    None,
                )
                .map_err(vkerr)?;
            let size = (w * h * 4) as u64;
            let staging = d
                .create_buffer(&vk::BufferCreateInfo::default().size(size).usage(vk::BufferUsageFlags::TRANSFER_SRC), None)
                .map_err(vkerr)?;
            let staging_mem = self.alloc(
                d.get_buffer_memory_requirements(staging),
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                vk::MemoryPropertyFlags::empty(),
            )?;
            d.bind_buffer_memory(staging, staging_mem, 0).map_err(vkerr)?;
            let mapped = d.map_memory(staging_mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(vkerr)? as *mut u8;
            Ok(CamTex { w, h, image, view, mem, staging, staging_mem, mapped, dirty: false, ready: false })
        }
    }

    fn destroy_cam(&self, t: &CamTex) {
        unsafe {
            let d = &self.device;
            d.unmap_memory(t.staging_mem);
            d.destroy_buffer(t.staging, None);
            d.free_memory(t.staging_mem, None);
            d.destroy_image_view(t.view, None);
            d.destroy_image(t.image, None);
            d.free_memory(t.mem, None);
        }
    }

    /// Sizes the webcam texture (before any capture image exists: their sets bind it).
    pub fn set_cam_size(&mut self, w: u32, h: u32) -> Result<(), String> {
        if (self.cam.w, self.cam.h) == (w, h) {
            return Ok(());
        }
        let t = self.create_cam(w, h)?;
        let old = std::mem::replace(&mut self.cam, t);
        self.destroy_cam(&old);
        Ok(())
    }

    pub fn cam_size(&self) -> (u32, u32) {
        (self.cam.w, self.cam.h)
    }

    /// Puts a webcam frame (RGBA, the texture's size) into staging; copied by the next convert.
    /// Only call while no conversion is in flight.
    pub fn put_cam(&mut self, px: &[u8]) {
        let t = &mut self.cam;
        if px.len() != (t.w * t.h * 4) as usize {
            return;
        }
        // SAFETY: the staging buffer is mapped with this size and not read by the GPU now.
        unsafe { std::ptr::copy_nonoverlapping(px.as_ptr(), t.mapped, px.len()) };
        t.dirty = true;
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            let d = &self.device;
            let _ = d.device_wait_idle();
            let cam = std::mem::replace(
                &mut self.cam,
                CamTex {
                    w: 0,
                    h: 0,
                    image: vk::Image::null(),
                    view: vk::ImageView::null(),
                    mem: vk::DeviceMemory::null(),
                    staging: vk::Buffer::null(),
                    staging_mem: vk::DeviceMemory::null(),
                    mapped: std::ptr::null_mut(),
                    dirty: false,
                    ready: false,
                },
            );
            if cam.w > 0 {
                self.destroy_cam(&cam);
            }
            d.destroy_pipeline(self.pipeline, None);
            d.destroy_pipeline_layout(self.layout, None);
            d.destroy_descriptor_pool(self.dpool, None);
            d.destroy_descriptor_set_layout(self.set_layout, None);
            d.destroy_sampler(self.sampler, None);
            d.destroy_command_pool(self.pool, None);
            if self.enc_pool != self.pool {
                d.destroy_command_pool(self.enc_pool, None);
            }
            d.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

pub fn color_range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1)
}

pub fn barrier(
    d: &ash::Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    range: vk::ImageSubresourceRange,
    old: vk::ImageLayout,
    new: vk::ImageLayout,
    _fam: Option<(u32, u32)>,
) {
    let b = [vk::ImageMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)
        .old_layout(old)
        .new_layout(new)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(range)];
    unsafe { d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&b)) };
}

/// Exports the implicit write fence of a dmabuf as a sync file (DMA_BUF_IOCTL_EXPORT_SYNC_FILE).
pub fn export_sync_file(dmabuf: &OwnedFd) -> Option<OwnedFd> {
    #[repr(C)]
    struct Arg {
        flags: u32,
        fd: i32,
    }
    // _IOWR('b', 2, struct dma_buf_export_sync_file)
    const IOCTL: libc::c_ulong = (3 << 30) | ((std::mem::size_of::<Arg>() as libc::c_ulong) << 16) | ((b'b' as libc::c_ulong) << 8) | 2;
    const DMA_BUF_SYNC_READ: u32 = 1;
    let mut arg = Arg { flags: DMA_BUF_SYNC_READ, fd: -1 };
    let r = unsafe { libc::ioctl(dmabuf.as_raw_fd(), IOCTL, &mut arg) };
    (r == 0 && arg.fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(arg.fd) })
}
