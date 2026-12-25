//! Vulkan context and render targets. All `unsafe` of luneo lives in this crate.
//!
//! Dmabuf path: images are created with a DRM format modifier the compositor accepts, exported
//! as dmabuf, and each carries its own timeline semaphore (exported as DRM syncobj) for explicit
//! sync: point 2k+1 = rendering done (acquire), 2k+2 = compositor done (release).
//! wl_shm path (B-134): plain images, read back into a shared file after each frame; the release
//! point is signalled from the host on wl_buffer.release. The device and path come from
//! [`crate::probe`].

use std::cell::Cell;
use std::os::fd::{FromRawFd, OwnedFd};
use std::time::Duration;

use ash::{ext, khr, vk};

use crate::NewBuffer;
use crate::probe::{self, Present, RenderPath};
use crate::shm::ShmFile;

pub const FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM; // = DRM ARGB8888

/// Format of sampled images (premultiplied RGBA).
const TEX_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

/// Slots of the bindless texture array (`tex[]` in the shaders).
pub const MAX_TEX: u32 = 1024;

pub(crate) struct Gpu {
    _entry: ash::Entry,
    instance: ash::Instance,
    pdev: vk::PhysicalDevice,
    pub device: ash::Device,
    queue: vk::Queue,
    qfam: u32,
    pool: vk::CommandPool,
    mem_fd: khr::external_memory_fd::Device,
    sem_fd: khr::external_semaphore_fd::Device,
    drm_mod: ext::image_drm_format_modifier::Device,
    mem_props: vk::PhysicalDeviceMemoryProperties,
    /// Modifiers usable as exportable colour attachment and accepted by the compositor.
    modifiers: Vec<u64>,
    pub path: RenderPath,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    sampler: vk::Sampler,
    set_layout: vk::DescriptorSetLayout,
    dpool: vk::DescriptorPool,
    set: vk::DescriptorSet,
    /// Timeline signalled by every submit (value = submit number): tells when the GPU is done
    /// with resources that are freed while frames may still use them.
    frames: vk::Semaphore,
    submitted: Cell<u64>,
}

/// A sampled image in one slot of the texture array.
pub(crate) struct Tex {
    image: vk::Image,
    view: vk::ImageView,
    mem: vk::DeviceMemory,
    pub slot: u32,
}

/// Something to destroy once the GPU passed a submit.
pub(crate) enum Grave {
    Tex(Tex),
    Buf(Buf),
    Cmd(vk::CommandBuffer),
}

/// A host-visible buffer read by shaders through its device address.
pub(crate) struct Buf {
    buf: vk::Buffer,
    mem: vk::DeviceMemory,
    ptr: *mut u8,
    pub size: usize,
    pub addr: u64,
}

/// Push constants, matching `PC` in the shaders.
#[repr(C)]
pub(crate) struct Push {
    pub size: [f32; 2],
    pub insts: u64,
    pub glyphs: u64,
    pub atlas: u64,
}

pub(crate) struct Target {
    pub w: u32,
    pub h: u32,
    pub image: vk::Image,
    pub view: vk::ImageView,
    mem: vk::DeviceMemory,
    pub sem: vk::Semaphore,
    pub cmd: vk::CommandBuffer,
    /// Last release point handed to the compositor (0 = never presented).
    pub release: u64,
    pub modifier: u64,
    /// Instances of the frame in flight on this target.
    pub insts: Option<Buf>,
    /// wl_shm output: readback buffer and the shared file (None on the dmabuf path).
    shm: Option<ShmOut>,
}

/// Readback of a target on the wl_shm path.
struct ShmOut {
    buf: vk::Buffer,
    mem: vk::DeviceMemory,
    ptr: *const u8,
    file: ShmFile,
}

/// Set by the first [`Gpu::new`]: the loader environment (lavapipe skipped or not) is settled.
static DRIVERS_DECIDED: std::sync::OnceLock<()> = std::sync::OnceLock::new();

impl Gpu {
    /// Vulkan on the best device for `main_device` (the compositor's dev_t, None without
    /// linux-dmabuf feedback) and `wanted` (its ARGB8888 modifiers): see [`crate::probe`].
    pub fn new(main_device: Option<u64>, wanted: &[u64]) -> Result<Gpu, String> {
        let e = |r: vk::Result| r.to_string();
        let mode = probe::mode()?;
        unsafe {
            // The loader opens every installed driver; lavapipe alone maps libLLVM (~5 MB PSS)
            // although it is only needed when no GPU can render. Skip it unless the user chose,
            // and load it in a second round only when nothing else works (B-134). Decided once,
            // by the first renderer at startup (no other thread yet): a renderer rebuilt later
            // (device lost) keeps that environment, because changing it while other threads run
            // is undefined behaviour.
            let first = DRIVERS_DECIDED.set(()).is_ok();
            let mut skip_lvp = first
                && std::env::var_os("VK_LOADER_DRIVERS_SELECT").is_none()
                && std::env::var_os("VK_LOADER_DRIVERS_DISABLE").is_none();
            if skip_lvp {
                std::env::set_var("VK_LOADER_DRIVERS_DISABLE", "*lvp*");
            }
            let entry = ash::Entry::load().map_err(|err| format!("no Vulkan loader ({err}); install vulkan-icd-loader"))?;
            let app = vk::ApplicationInfo::default().application_name(c"luneo").api_version(vk::API_VERSION_1_3);
            let (instance, cands, choice) = loop {
                let created = entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None);
                let result = match created {
                    Ok(instance) => {
                        let found = instance.enumerate_physical_devices().map(|list| {
                            list.into_iter().map(|p| probe::caps(&instance, p, main_device)).collect::<Vec<_>>()
                        });
                        match found {
                            Ok(cands) => {
                                let choice = probe::choose(&cands, mode, main_device, |i| {
                                    probe::usable_modifiers(&instance, cands[i].pdev, wanted)
                                });
                                Ok((instance, cands, choice))
                            }
                            Err(r) => {
                                instance.destroy_instance(None);
                                Err(r)
                            }
                        }
                    }
                    Err(r) => Err(r),
                };
                let failed = match &result {
                    Ok((_, _, Ok(_))) => false,
                    Ok((_, _, Err(_))) | Err(vk::Result::ERROR_INCOMPATIBLE_DRIVER) => true,
                    Err(_) => false,
                };
                if failed && skip_lvp {
                    // Nothing without lavapipe: try again with it.
                    if let Ok((instance, ..)) = result {
                        instance.destroy_instance(None);
                    }
                    std::env::remove_var("VK_LOADER_DRIVERS_DISABLE");
                    skip_lvp = false;
                    continue;
                }
                match result {
                    Ok((instance, cands, Ok(choice))) => break (instance, cands, choice),
                    Ok((instance, _, Err(msg))) => {
                        instance.destroy_instance(None);
                        return Err(msg);
                    }
                    // Errors say what is missing (B-132: a fresh install only printed Vulkan's own
                    // words, "Initialization of an object has failed").
                    Err(vk::Result::ERROR_INCOMPATIBLE_DRIVER) => {
                        return Err("no Vulkan 1.3 driver (install vulkan-radeon, vulkan-intel or nvidia-utils for \
                            the GPU, or vulkan-swrast for software rendering)"
                            .to_string());
                    }
                    Err(r) => return Err(format!("Vulkan instance: {r}")),
                }
            };
            let caps = &cands[choice.index];
            let pdev = caps.pdev;
            let gpu_name = caps.name.clone();
            let qfam = caps.qfam.ok_or("no graphics queue")?;
            let present = choice.path.present;
            let prio = [1.0];
            let qinfo = [vk::DeviceQueueCreateInfo::default().queue_family_index(qfam).queue_priorities(&prio)];
            let ext_names: Vec<*const std::ffi::c_char> = match present {
                Present::Dmabuf => probe::DMABUF_EXTS.iter().map(|n| n.as_ptr()).collect(),
                Present::Shm => Vec::new(),
            };
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true).synchronization2(true);
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default()
                .timeline_semaphore(true)
                .buffer_device_address(true)
                .runtime_descriptor_array(true)
                .descriptor_binding_partially_bound(true)
                .descriptor_binding_sampled_image_update_after_bind(true)
                .descriptor_binding_update_unused_while_pending(true)
                .shader_sampled_image_array_non_uniform_indexing(true);
            let dinfo = vk::DeviceCreateInfo::default()
                .queue_create_infos(&qinfo)
                .enabled_extension_names(&ext_names)
                .push_next(&mut f13)
                .push_next(&mut f12);
            let device = match instance.create_device(pdev, &dinfo, None) {
                Ok(d) => d,
                Err(r) => {
                    instance.destroy_instance(None);
                    return Err(format!("Vulkan device on {gpu_name}: {r}"));
                }
            };
            let queue = device.get_device_queue(qfam, 0);
            let pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .queue_family_index(qfam)
                        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                    None,
                )
                .map_err(e)?;

            let mut gpu = Gpu {
                mem_fd: khr::external_memory_fd::Device::new(&instance, &device),
                sem_fd: khr::external_semaphore_fd::Device::new(&instance, &device),
                drm_mod: ext::image_drm_format_modifier::Device::new(&instance, &device),
                mem_props: instance.get_physical_device_memory_properties(pdev),
                _entry: entry,
                instance,
                pdev,
                device,
                queue,
                qfam,
                pool,
                modifiers: choice.modifiers,
                path: choice.path,
                layout: vk::PipelineLayout::null(),
                pipeline: vk::Pipeline::null(),
                sampler: vk::Sampler::null(),
                set_layout: vk::DescriptorSetLayout::null(),
                dpool: vk::DescriptorPool::null(),
                set: vk::DescriptorSet::null(),
                frames: vk::Semaphore::null(),
                submitted: Cell::new(0),
            };
            let mut sem_type =
                vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE).initial_value(0);
            gpu.frames =
                gpu.device.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut sem_type), None).map_err(e)?;
            gpu.create_textures()?;
            gpu.create_pipeline()?;
            Ok(gpu)
        }
    }

    /// Sampler, the bindless set layout (one partially bound, update-after-bind array of
    /// combined image samplers) and its single descriptor set.
    fn create_textures(&mut self) -> Result<(), String> {
        let e = |r: vk::Result| r.to_string();
        unsafe {
            let d = &self.device;
            self.sampler = d
                .create_sampler(
                    &vk::SamplerCreateInfo::default()
                        .mag_filter(vk::Filter::LINEAR)
                        .min_filter(vk::Filter::LINEAR)
                        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                    None,
                )
                .map_err(e)?;
            let samplers = vec![self.sampler; MAX_TEX as usize];
            let binding = [vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(MAX_TEX)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)
                .immutable_samplers(&samplers)];
            let flags = [vk::DescriptorBindingFlags::PARTIALLY_BOUND
                | vk::DescriptorBindingFlags::UPDATE_AFTER_BIND
                | vk::DescriptorBindingFlags::UPDATE_UNUSED_WHILE_PENDING];
            let mut bf = vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&flags);
            self.set_layout = d
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default()
                        .flags(vk::DescriptorSetLayoutCreateFlags::UPDATE_AFTER_BIND_POOL)
                        .bindings(&binding)
                        .push_next(&mut bf),
                    None,
                )
                .map_err(e)?;
            let sizes = [vk::DescriptorPoolSize { ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER, descriptor_count: MAX_TEX }];
            self.dpool = d
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .flags(vk::DescriptorPoolCreateFlags::UPDATE_AFTER_BIND)
                        .max_sets(1)
                        .pool_sizes(&sizes),
                    None,
                )
                .map_err(e)?;
            let layouts = [self.set_layout];
            self.set = d
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default().descriptor_pool(self.dpool).set_layouts(&layouts),
                )
                .map_err(e)?[0];
            Ok(())
        }
    }

    /// Value of the last submit (see `frames`).
    pub fn submitted(&self) -> u64 {
        self.submitted.get()
    }

    /// Value the GPU has completed.
    pub fn completed(&self) -> u64 {
        unsafe { self.device.get_semaphore_counter_value(self.frames) }.unwrap_or(0)
    }

    fn next_submit(&self) -> u64 {
        self.submitted.set(self.submitted.get() + 1);
        self.submitted.get()
    }

    pub fn bury(&self, g: Grave) {
        match g {
            Grave::Tex(t) => unsafe {
                self.device.destroy_image_view(t.view, None);
                self.device.destroy_image(t.image, None);
                self.device.free_memory(t.mem, None);
            },
            Grave::Buf(b) => self.destroy_buf(b),
            Grave::Cmd(c) => unsafe { self.device.free_command_buffers(self.pool, &[c]) },
        }
    }

    /// Uploads images (`w`, `h`, premultiplied RGBA rows, slot) in one submit and points their
    /// slots at them. Returns the textures plus the staging buffer and command buffer, which
    /// may be freed once [`Gpu::completed`] reaches the returned submit value.
    #[allow(clippy::type_complexity)]
    pub fn upload_textures(&self, items: &[(u32, u32, &[u8], u32)]) -> Result<(Vec<Tex>, Vec<Grave>, u64), String> {
        let e = |r: vk::Result| r.to_string();
        let total: usize = items.iter().map(|i| i.2.len()).sum();
        let staging = self.create_buf(total.max(4))?;
        let mut texs = Vec::new();
        unsafe {
            let d = &self.device;
            let cmd = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )
                .map_err(e)?[0];
            d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
                .map_err(e)?;
            let mut off = 0usize;
            for &(w, h, px, slot) in items {
                self.write_buf(&staging, off, px);
                let image = d
                    .create_image(
                        &vk::ImageCreateInfo::default()
                            .image_type(vk::ImageType::TYPE_2D)
                            .format(TEX_FORMAT)
                            .extent(vk::Extent3D { width: w, height: h, depth: 1 })
                            .mip_levels(1)
                            .array_layers(1)
                            .samples(vk::SampleCountFlags::TYPE_1)
                            .tiling(vk::ImageTiling::OPTIMAL)
                            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
                            .initial_layout(vk::ImageLayout::UNDEFINED),
                        None,
                    )
                    .map_err(e)?;
                let req = d.get_image_memory_requirements(image);
                let ti = self
                    .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::empty(), vk::MemoryPropertyFlags::DEVICE_LOCAL)
                    .ok_or("no memory type")?;
                let mem = d
                    .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ti), None)
                    .map_err(e)?;
                d.bind_image_memory(image, mem, 0).map_err(e)?;
                let view = d
                    .create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(image)
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(TEX_FORMAT)
                            .subresource_range(color_range()),
                        None,
                    )
                    .map_err(e)?;
                let to_dst = [vk::ImageMemoryBarrier2::default()
                    .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .image(image)
                    .subresource_range(color_range())];
                d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&to_dst));
                let region = vk::BufferImageCopy::default()
                    .buffer_offset(off as u64)
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_extent(vk::Extent3D { width: w, height: h, depth: 1 });
                d.cmd_copy_buffer_to_image(cmd, staging.buf, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[region]);
                // Later submits on this queue sample it: their fragment reads wait for the copy.
                let to_read = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COPY)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .image(image)
                    .subresource_range(color_range())];
                d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&to_read));
                off += px.len();
                texs.push(Tex { image, view, mem, slot });
            }
            d.end_command_buffer(cmd).map_err(e)?;
            let value = self.next_submit();
            let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            let signal = [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.frames)
                .value(value)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let submit = [vk::SubmitInfo2::default().command_buffer_infos(&cmds).signal_semaphore_infos(&signal)];
            d.queue_submit2(self.queue, &submit, vk::Fence::null()).map_err(e)?;
            let infos: Vec<[vk::DescriptorImageInfo; 1]> = texs
                .iter()
                .map(|t| [vk::DescriptorImageInfo::default().image_view(t.view).image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)])
                .collect();
            let writes: Vec<vk::WriteDescriptorSet> = texs
                .iter()
                .zip(&infos)
                .map(|(t, info)| {
                    vk::WriteDescriptorSet::default()
                        .dst_set(self.set)
                        .dst_binding(0)
                        .dst_array_element(t.slot)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(info)
                })
                .collect();
            d.update_descriptor_sets(&writes, &[]);
            Ok((texs, vec![Grave::Buf(staging), Grave::Cmd(cmd)], value))
        }
    }

    fn create_pipeline(&mut self) -> Result<(), String> {
        let e = |r: vk::Result| r.to_string();
        unsafe {
            let d = &self.device;
            let module = |bytes: &[u8]| {
                let code = ash::util::read_spv(&mut std::io::Cursor::new(bytes)).unwrap();
                d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)
            };
            let vs = module(include_bytes!(concat!(env!("OUT_DIR"), "/quad.vert.spv"))).map_err(e)?;
            let fs = module(include_bytes!(concat!(env!("OUT_DIR"), "/quad.frag.spv"))).map_err(e)?;
            let ranges = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
                .size(std::mem::size_of::<Push>() as u32)];
            let sets = [self.set_layout];
            self.layout = d
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default().set_layouts(&sets).push_constant_ranges(&ranges),
                    None,
                )
                .map_err(e)?;
            let stages = [
                vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(vs).name(c"main"),
                vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(fs).name(c"main"),
            ];
            let vin = vk::PipelineVertexInputStateCreateInfo::default();
            let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
            let vp = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
            let rs = vk::PipelineRasterizationStateCreateInfo::default()
                .polygon_mode(vk::PolygonMode::FILL)
                .cull_mode(vk::CullModeFlags::NONE)
                .line_width(1.0);
            let ms = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
            // Premultiplied alpha "over".
            let blend = [vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .color_blend_op(vk::BlendOp::ADD)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .alpha_blend_op(vk::BlendOp::ADD)
                .color_write_mask(vk::ColorComponentFlags::RGBA)];
            let cb = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend);
            let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
            let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);
            let formats = [FORMAT];
            let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
            let info = vk::GraphicsPipelineCreateInfo::default()
                .stages(&stages)
                .vertex_input_state(&vin)
                .input_assembly_state(&ia)
                .viewport_state(&vp)
                .rasterization_state(&rs)
                .multisample_state(&ms)
                .color_blend_state(&cb)
                .dynamic_state(&dynamic)
                .layout(self.layout)
                .push_next(&mut rendering);
            let p = d
                .create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
                .map_err(|(_, r)| r.to_string())?;
            self.pipeline = p[0];
            d.destroy_shader_module(vs, None);
            d.destroy_shader_module(fs, None);
            Ok(())
        }
    }

    /// First memory type with `required` (and `preferred` if possible). AMD device-coherent
    /// types are skipped: using them without the deviceCoherentMemory feature is invalid
    /// (picking one for the dmabuf gave random corruption in the compositor).
    fn memory_type(&self, bits: u32, required: vk::MemoryPropertyFlags, preferred: vk::MemoryPropertyFlags) -> Option<u32> {
        let ok = |i: &u32| {
            let f = self.mem_props.memory_types[*i as usize].property_flags;
            bits & (1 << i) != 0 && f.contains(required) && !f.contains(vk::MemoryPropertyFlags::DEVICE_COHERENT_AMD)
        };
        let has = |i: &u32| self.mem_props.memory_types[*i as usize].property_flags.contains(preferred);
        let mut all = (0..self.mem_props.memory_type_count).filter(ok);
        (0..self.mem_props.memory_type_count).filter(ok).find(has).or_else(|| all.next())
    }

    /// Host-visible storage buffer with a device address, persistently mapped.
    pub fn create_buf(&self, size: usize) -> Result<Buf, String> {
        let e = |r: vk::Result| r.to_string();
        unsafe {
            let d = &self.device;
            let buf = d
                .create_buffer(
                    &vk::BufferCreateInfo::default()
                        .size(size as u64)
                        .usage(
                            vk::BufferUsageFlags::STORAGE_BUFFER
                                | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS
                                | vk::BufferUsageFlags::TRANSFER_SRC,
                        ),
                    None,
                )
                .map_err(e)?;
            let req = d.get_buffer_memory_requirements(buf);
            let want = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let type_index = self
                .memory_type(req.memory_type_bits, want, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .ok_or("no host-visible memory")?;
            let mut flags = vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
            let mem = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(type_index)
                        .push_next(&mut flags),
                    None,
                )
                .map_err(e)?;
            d.bind_buffer_memory(buf, mem, 0).map_err(e)?;
            let ptr = d.map_memory(mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(e)? as *mut u8;
            let addr = d.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(buf));
            Ok(Buf { buf, mem, ptr, size, addr })
        }
    }

    pub fn write_buf<T: Copy>(&self, b: &Buf, offset_items: usize, items: &[T]) {
        let sz = std::mem::size_of_val(items);
        let off = offset_items * std::mem::size_of::<T>();
        assert!(off + sz <= b.size);
        unsafe { std::ptr::copy_nonoverlapping(items.as_ptr() as *const u8, b.ptr.add(off), sz) };
    }

    pub fn destroy_buf(&self, b: Buf) {
        unsafe {
            self.device.unmap_memory(b.mem);
            self.device.destroy_buffer(b.buf, None);
            self.device.free_memory(b.mem, None);
        }
    }

    /// Records the instanced draws (inside `render`): one per range of instances, each with its
    /// clip as scissor (first, count, physical x/y/w/h; None: the whole target).
    pub fn draw(&self, cmd: vk::CommandBuffer, w: u32, h: u32, push: &Push, segs: &[(u32, u32, Option<[i32; 4]>)]) {
        unsafe {
            let d = &self.device;
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
            d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::GRAPHICS, self.layout, 0, &[self.set], &[]);
            d.cmd_set_viewport(
                cmd,
                0,
                &[vk::Viewport { x: 0.0, y: 0.0, width: w as f32, height: h as f32, min_depth: 0.0, max_depth: 1.0 }],
            );
            let bytes = std::slice::from_raw_parts(push as *const Push as *const u8, std::mem::size_of::<Push>());
            d.cmd_push_constants(cmd, self.layout, vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT, 0, bytes);
            for &(first, count, clip) in segs {
                let r = match clip {
                    None => vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: w, height: h } },
                    Some([x, y, cw, ch]) => {
                        let (x0, y0) = (x.clamp(0, w as i32), y.clamp(0, h as i32));
                        let (x1, y1) = ((x + cw).clamp(0, w as i32), (y + ch).clamp(0, h as i32));
                        vk::Rect2D {
                            offset: vk::Offset2D { x: x0, y: y0 },
                            extent: vk::Extent2D { width: (x1 - x0) as u32, height: (y1 - y0) as u32 },
                        }
                    }
                };
                if r.extent.width == 0 || r.extent.height == 0 {
                    continue;
                }
                d.cmd_set_scissor(cmd, 0, &[r]);
                d.cmd_draw(cmd, 6, count, 0, first);
            }
        }
    }

    /// Creates a render target for the chosen path, with what the caller hands the compositor.
    pub fn create_target(&self, w: u32, h: u32) -> Result<(Target, NewBuffer), String> {
        match self.path.present {
            Present::Dmabuf => {
                let (t, planes, timeline) = self.create_dmabuf_target(w, h)?;
                let modifier = t.modifier;
                Ok((t, NewBuffer::Dmabuf { modifier, planes, timeline }))
            }
            Present::Shm => self.create_shm_target(w, h),
        }
    }

    /// Plain image, readback buffer and shared file for the wl_shm path.
    fn create_shm_target(&self, w: u32, h: u32) -> Result<(Target, NewBuffer), String> {
        let e = |r: vk::Result| r.to_string();
        let size = w as usize * h as usize * 4;
        let file = ShmFile::new(size)?;
        let fd = file.fd().try_clone_to_owned().map_err(|e| e.to_string())?;
        unsafe {
            let d = &self.device;
            let image = d
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(FORMAT)
                        .extent(vk::Extent3D { width: w, height: h, depth: 1 })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .map_err(e)?;
            let req = d.get_image_memory_requirements(image);
            let ti = self
                .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::empty(), vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .ok_or("no memory type")?;
            let mem = d
                .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ti), None)
                .map_err(e)?;
            d.bind_image_memory(image, mem, 0).map_err(e)?;
            let view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(FORMAT)
                        .subresource_range(color_range()),
                    None,
                )
                .map_err(e)?;
            let buf = d
                .create_buffer(
                    &vk::BufferCreateInfo::default().size(size as u64).usage(vk::BufferUsageFlags::TRANSFER_DST),
                    None,
                )
                .map_err(e)?;
            let breq = d.get_buffer_memory_requirements(buf);
            // Cached: the CPU reads every byte (uncached reads from a GPU heap are very slow).
            let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let bti = self
                .memory_type(breq.memory_type_bits, host, vk::MemoryPropertyFlags::HOST_CACHED)
                .ok_or("no host memory")?;
            let bmem = d
                .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(breq.size).memory_type_index(bti), None)
                .map_err(e)?;
            d.bind_buffer_memory(buf, bmem, 0).map_err(e)?;
            let ptr = d.map_memory(bmem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(e)? as *const u8;
            let mut sem_type =
                vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE).initial_value(0);
            let sem = d.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut sem_type), None).map_err(e)?;
            let cmd = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )
                .map_err(e)?[0];
            let shm = Some(ShmOut { buf, mem: bmem, ptr, file });
            let t = Target { w, h, image, view, mem, sem, cmd, release: 0, modifier: 0, insts: None, shm };
            Ok((t, NewBuffer::Shm { fd, stride: w * 4, size: size as u32 }))
        }
    }

    /// wl_shm path: waits until frame `acquire` of `t` is read back and copies it into the
    /// shared file (no-op on the dmabuf path). A frame slower than `timeout` is waited for until
    /// the GPU is idle; Err only when it still isn't drawn then (device lost).
    pub fn finish_shm(&self, t: &Target, acquire: u64, timeout: Duration) -> Result<(), vk::Result> {
        let Some(out) = &t.shm else { return Ok(()) };
        if !self.wait_point(t, acquire, timeout) {
            eprintln!("luneo-render: shm frame not drawn after {timeout:?}; waiting for the GPU");
            unsafe { self.device.device_wait_idle() }?;
            if unsafe { self.device.get_semaphore_counter_value(t.sem) }? < acquire {
                return Err(vk::Result::ERROR_DEVICE_LOST);
            }
        }
        unsafe { out.file.write_from(out.ptr, (t.w * t.h * 4) as usize) };
        Ok(())
    }

    /// Creates an exportable render target. Returns it with the dmabuf planes and the syncobj fd.
    #[allow(clippy::type_complexity)]
    fn create_dmabuf_target(&self, w: u32, h: u32) -> Result<(Target, Vec<(OwnedFd, u32, u32)>, OwnedFd), String> {
        let e = |r: vk::Result| r.to_string();
        unsafe {
            let d = &self.device;
            let mut mod_list = vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&self.modifiers);
            let mut ext_mem =
                vk::ExternalMemoryImageCreateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(FORMAT)
                .extent(vk::Extent3D { width: w, height: h, depth: 1 })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .push_next(&mut mod_list)
                .push_next(&mut ext_mem);
            let image = d.create_image(&info, None).map_err(e)?;

            let req = d.get_image_memory_requirements(image);
            let type_index = self
                .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::empty(), vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .ok_or("no memory type")?;
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let mut export =
                vk::ExportMemoryAllocateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let alloc = vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(type_index)
                .push_next(&mut dedicated)
                .push_next(&mut export);
            let mem = d.allocate_memory(&alloc, None).map_err(e)?;
            d.bind_image_memory(image, mem, 0).map_err(e)?;

            let mut mod_props = vk::ImageDrmFormatModifierPropertiesEXT::default();
            self.drm_mod.get_image_drm_format_modifier_properties(image, &mut mod_props).map_err(e)?;
            let modifier = mod_props.drm_format_modifier;
            let plane_count = self
                .plane_count(modifier)
                .ok_or("modifier without properties")?;

            let fd = self
                .mem_fd
                .get_memory_fd(
                    &vk::MemoryGetFdInfoKHR::default()
                        .memory(mem)
                        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT),
                )
                .map_err(e)?;
            let fd = OwnedFd::from_raw_fd(fd);
            let aspects = [
                vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
                vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
                vk::ImageAspectFlags::MEMORY_PLANE_2_EXT,
                vk::ImageAspectFlags::MEMORY_PLANE_3_EXT,
            ];
            let mut planes = Vec::new();
            for aspect in aspects.iter().take(plane_count as usize) {
                let layout = d.get_image_subresource_layout(
                    image,
                    vk::ImageSubresource { aspect_mask: *aspect, mip_level: 0, array_layer: 0 },
                );
                planes.push((fd.try_clone().map_err(|e| e.to_string())?, layout.offset as u32, layout.row_pitch as u32));
            }

            let view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(FORMAT)
                        .subresource_range(color_range()),
                    None,
                )
                .map_err(e)?;

            let mut sem_type =
                vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE).initial_value(0);
            let mut sem_export = vk::ExportSemaphoreCreateInfo::default()
                .handle_types(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD);
            let sem = d
                .create_semaphore(
                    &vk::SemaphoreCreateInfo::default().push_next(&mut sem_type).push_next(&mut sem_export),
                    None,
                )
                .map_err(e)?;
            // On Mesa drivers an opaque semaphore fd is a DRM syncobj fd (verify on other drivers).
            let sem_fd = self
                .sem_fd
                .get_semaphore_fd(
                    &vk::SemaphoreGetFdInfoKHR::default()
                        .semaphore(sem)
                        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD),
                )
                .map_err(e)?;

            let cmd = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )
                .map_err(e)?[0];

            let t = Target { w, h, image, view, mem, sem, cmd, release: 0, modifier, insts: None, shm: None };
            Ok((t, planes, OwnedFd::from_raw_fd(sem_fd)))
        }
    }

    fn plane_count(&self, modifier: u64) -> Option<u32> {
        unsafe {
            let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
            let mut fp = vk::FormatProperties2::default().push_next(&mut list);
            self.instance.get_physical_device_format_properties2(self.pdev, FORMAT, &mut fp);
            let mut props = vec![vk::DrmFormatModifierPropertiesEXT::default(); list.drm_format_modifier_count as usize];
            list.p_drm_format_modifier_properties = props.as_mut_ptr();
            let mut fp = vk::FormatProperties2::default().push_next(&mut list);
            self.instance.get_physical_device_format_properties2(self.pdev, FORMAT, &mut fp);
            props.iter().find(|p| p.drm_format_modifier == modifier).map(|p| p.drm_format_modifier_plane_count)
        }
    }

    /// True once the compositor has released the target (or it was never presented).
    pub fn is_free(&self, t: &Target) -> bool {
        t.release == 0 || unsafe { self.device.get_semaphore_counter_value(t.sem) }.is_ok_and(|v| v >= t.release)
    }

    /// Blocks up to `timeout` until the last frame drawn into `t` is finished (its acquire point), not until the
    /// compositor is done with it.
    pub fn wait_own(&self, t: &Target, timeout: Duration) -> bool {
        t.release == 0 || self.wait_point(t, t.release - 1, timeout)
    }

    /// Blocks up to `timeout` for the release point: a timeout is `Ok(false)`, a GPU error (device lost) an `Err`.
    pub fn try_wait_free(&self, t: &Target, timeout: Duration) -> Result<bool, vk::Result> {
        if self.is_free(t) {
            return Ok(true);
        }
        let sems = [t.sem];
        let vals = [t.release];
        let info = vk::SemaphoreWaitInfo::default().semaphores(&sems).values(&vals);
        match unsafe { self.device.wait_semaphores(&info, timeout.as_nanos() as u64) } {
            Ok(()) => Ok(true),
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Blocks up to `timeout` until the target's timeline reaches `value` (implicit-sync
    /// fallback: the frame is drawn before the commit).
    pub fn wait_point(&self, t: &Target, value: u64, timeout: Duration) -> bool {
        let sems = [t.sem];
        let vals = [value];
        let info = vk::SemaphoreWaitInfo::default().semaphores(&sems).values(&vals);
        unsafe { self.device.wait_semaphores(&info, timeout.as_nanos() as u64) }.is_ok()
    }

    /// Signals the target's release point from the host (implicit-sync fallback: the
    /// compositor released the wl_buffer).
    pub fn host_release(&self, t: &Target) {
        if self.is_free(t) {
            return;
        }
        let info = vk::SemaphoreSignalInfo::default().semaphore(t.sem).value(t.release);
        if let Err(e) = unsafe { self.device.signal_semaphore(&info) } {
            eprintln!("luneo-render: host release: {e}");
        }
    }

    /// Records `record` between ownership/layout barriers and dynamic rendering into `t`,
    /// submits, and returns the (acquire, release) points for the compositor. `t` must be free
    /// ([`Gpu::is_free`]): its command buffer and timeline are reused. On an error nothing was
    /// submitted and `t` keeps its old release point.
    pub fn render(
        &self,
        t: &mut Target,
        clear: [f32; 4],
        record: impl FnOnce(&ash::Device, vk::CommandBuffer),
    ) -> Result<(u64, u64), vk::Result> {
        unsafe {
            let d = &self.device;
            let cmd = t.cmd;
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())?;
            d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
            // Contents are discarded, so no ownership acquire from the foreign queue is needed:
            // a plain UNDEFINED transition.
            let acquire = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::NONE)
                .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(t.image)
                .subresource_range(color_range())];
            d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&acquire));

            let att = [vk::RenderingAttachmentInfo::default()
                .image_view(t.view)
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)
                .clear_value(vk::ClearValue { color: vk::ClearColorValue { float32: clear } })];
            let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: t.w, height: t.h } };
            d.cmd_begin_rendering(
                cmd,
                &vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&att),
            );
            record(d, cmd);
            d.cmd_end_rendering(cmd);

            if let Some(out_buf) = t.shm.as_ref().map(|o| o.buf) {
                // wl_shm: copy into the readback buffer for the CPU.
                let to_src = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                    .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                    .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .image(t.image)
                    .subresource_range(color_range())];
                d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&to_src));
                let region = vk::BufferImageCopy::default()
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_extent(vk::Extent3D { width: t.w, height: t.h, depth: 1 });
                d.cmd_copy_image_to_buffer(cmd, t.image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, out_buf, &[region]);
                let to_host = [vk::BufferMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COPY)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)
                    .buffer(out_buf)
                    .size(vk::WHOLE_SIZE)];
                d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().buffer_memory_barriers(&to_host));
                return self.submit_target(t, cmd);
            }
            // Hand it to the compositor.
            let release = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .dst_access_mask(vk::AccessFlags2::MEMORY_READ)
                .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(self.qfam)
                .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                .image(t.image)
                .subresource_range(color_range())];
            d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&release));
            self.submit_target(t, cmd)
        }
    }

    /// Ends `cmd` and submits it: signals `t`'s acquire point and the frame counter.
    fn submit_target(&self, t: &mut Target, cmd: vk::CommandBuffer) -> Result<(u64, u64), vk::Result> {
        unsafe {
            let d = &self.device;
            d.end_command_buffer(cmd)?;

            let acquire_point = t.release + 1;
            let release_point = t.release + 2;
            let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            let signal = [
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(t.sem)
                    .value(acquire_point)
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.frames)
                    .value(self.submitted.get() + 1)
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
            ];
            let submit = [vk::SubmitInfo2::default().command_buffer_infos(&cmds).signal_semaphore_infos(&signal)];
            d.queue_submit2(self.queue, &submit, vk::Fence::null())?;
            // Count the submit only once it happened: graves wait for this value.
            self.next_submit();
            t.release = release_point;
            Ok((acquire_point, release_point))
        }
    }

    pub fn destroy_target(&self, mut t: Target) {
        if let Some(b) = t.insts.take() {
            self.destroy_buf(b);
        }
        unsafe {
            let d = &self.device;
            if let Some(out) = t.shm.take() {
                d.unmap_memory(out.mem);
                d.destroy_buffer(out.buf, None);
                d.free_memory(out.mem, None);
            }
            d.free_command_buffers(self.pool, &[t.cmd]);
            d.destroy_semaphore(t.sem, None);
            d.destroy_image_view(t.view, None);
            d.destroy_image(t.image, None);
            d.free_memory(t.mem, None);
        }
    }

    pub fn wait_idle(&self) {
        unsafe { self.device.device_wait_idle() }.ok();
    }

    /// Renders offscreen into a plain image and reads it back (BGRA, premultiplied).
    /// For snapshots and tests; blocks until the GPU is done.
    pub fn snapshot(&self, w: u32, h: u32, record: impl FnOnce(vk::CommandBuffer)) -> Result<Vec<u8>, String> {
        let e = |r: vk::Result| r.to_string();
        unsafe {
            let d = &self.device;
            let image = d
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(FORMAT)
                        .extent(vk::Extent3D { width: w, height: h, depth: 1 })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .map_err(e)?;
            let req = d.get_image_memory_requirements(image);
            let ti = self
                .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::empty(), vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .ok_or("no memory type")?;
            let mem = d
                .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ti), None)
                .map_err(e)?;
            d.bind_image_memory(image, mem, 0).map_err(e)?;
            let view = d
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(FORMAT)
                        .subresource_range(color_range()),
                    None,
                )
                .map_err(e)?;

            let size = (w * h * 4) as u64;
            let buf = d
                .create_buffer(&vk::BufferCreateInfo::default().size(size).usage(vk::BufferUsageFlags::TRANSFER_DST), None)
                .map_err(e)?;
            let breq = d.get_buffer_memory_requirements(buf);
            let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let bti = self
                .memory_type(breq.memory_type_bits, host, vk::MemoryPropertyFlags::HOST_CACHED)
                .ok_or("no host memory")?;
            let bmem = d
                .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(breq.size).memory_type_index(bti), None)
                .map_err(e)?;
            d.bind_buffer_memory(buf, bmem, 0).map_err(e)?;

            let cmd = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )
                .map_err(e)?[0];
            d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
                .map_err(e)?;
            let to_att = [vk::ImageMemoryBarrier2::default()
                .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .image(image)
                .subresource_range(color_range())];
            d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&to_att));
            let att = [vk::RenderingAttachmentInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)
                .clear_value(vk::ClearValue { color: vk::ClearColorValue { float32: [0.0; 4] } })];
            let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: w, height: h } };
            d.cmd_begin_rendering(cmd, &vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&att));
            record(cmd);
            d.cmd_end_rendering(cmd);
            let to_src = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .image(image)
                .subresource_range(color_range())];
            d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&to_src));
            let region = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D { width: w, height: h, depth: 1 });
            d.cmd_copy_image_to_buffer(cmd, image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, buf, &[region]);
            d.end_command_buffer(cmd).map_err(e)?;
            let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            let signal = [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.frames)
                .value(self.next_submit())
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let submit = [vk::SubmitInfo2::default().command_buffer_infos(&cmds).signal_semaphore_infos(&signal)];
            d.queue_submit2(self.queue, &submit, vk::Fence::null()).map_err(e)?;
            d.queue_wait_idle(self.queue).map_err(e)?;

            let ptr = d.map_memory(bmem, 0, size, vk::MemoryMapFlags::empty()).map_err(e)? as *const u8;
            let out = std::slice::from_raw_parts(ptr, size as usize).to_vec();
            d.unmap_memory(bmem);
            d.free_command_buffers(self.pool, &[cmd]);
            d.destroy_buffer(buf, None);
            d.free_memory(bmem, None);
            d.destroy_image_view(view, None);
            d.destroy_image(image, None);
            d.free_memory(mem, None);
            Ok(out)
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            self.device.device_wait_idle().ok();
            self.device.destroy_pipeline(self.pipeline, None);
            self.device.destroy_pipeline_layout(self.layout, None);
            self.device.destroy_descriptor_pool(self.dpool, None);
            self.device.destroy_descriptor_set_layout(self.set_layout, None);
            self.device.destroy_sampler(self.sampler, None);
            self.device.destroy_semaphore(self.frames, None);
            self.device.destroy_command_pool(self.pool, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

fn color_range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    }
}
