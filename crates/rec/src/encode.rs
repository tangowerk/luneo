//! H.264 and H.265 encoding with Vulkan Video (VK_KHR_video_encode_h264 / _h265).
//!
//! IDR + P frames only (one reference, two DPB slots in one array image), constant QP (rate
//! control disabled) when the driver offers it. H.264: High profile, POC type 2. H.265: Main
//! profile, each P frame carries its own short-term RPS (the previous picture). Parameter sets
//! come back from the driver (`vkGetEncodedVideoSessionParametersKHR`) as Annex B and feed the
//! MP4 `avcC` / `hvcC`.

use ash::vk;
use ash::vk::native::*;

use crate::gpu::{Gpu, NV12, Nv12, vkerr};

/// Bitstream buffer per frame (a 3440x1440 IDR at QP 14 stays well below).
const BITSTREAM: u64 = 16 << 20;

/// Video codec of a recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
}

impl Codec {
    pub fn parse(s: &str) -> Option<Codec> {
        match s {
            "h264" | "avc" => Some(Codec::H264),
            "h265" | "hevc" => Some(Codec::H265),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::H265 => "h265",
        }
    }

    pub fn op(self) -> vk::VideoCodecOperationFlagsKHR {
        match self {
            Codec::H264 => vk::VideoCodecOperationFlagsKHR::ENCODE_H264,
            Codec::H265 => vk::VideoCodecOperationFlagsKHR::ENCODE_H265,
        }
    }
}

/// Parameter sets for the MP4 sample entry (NAL units without start codes).
#[derive(Clone, Debug)]
pub enum Headers {
    Avc { sps: Vec<u8>, pps: Vec<u8> },
    Hevc { vps: Vec<u8>, sps: Vec<u8>, pps: Vec<u8> },
}

pub struct Encoded {
    /// NAL units without start codes.
    pub nals: Vec<Vec<u8>>,
    pub idr: bool,
}

pub struct Encoder {
    /// Coded (aligned) size.
    pub aw: u32,
    pub ah: u32,
    session: vk::VideoSessionKHR,
    params: vk::VideoSessionParametersKHR,
    session_mem: Vec<vk::DeviceMemory>,
    dpb: vk::Image,
    dpb_mem: vk::DeviceMemory,
    dpb_views: [vk::ImageView; 2],
    bits: vk::Buffer,
    bits_mem: vk::DeviceMemory,
    bits_ptr: *const u8,
    bits_coherent: bool,
    query: vk::QueryPool,
    cmd: vk::CommandBuffer,
    pub timeline: vk::Semaphore,
    pub value: u64,
    pub codec: Codec,
    pub headers: Headers,
    qp: i32,
    rc_disabled: bool,
    rc_mode: vk::VideoEncodeRateControlModeFlagsKHR,
    started: bool,
    frame_num: u32,
    /// H.265 picture order count since the last IDR.
    poc: i32,
    idr_id: u16,
    slot: u32,
    has_ref: bool,
    /// Submitted frame not collected yet (its IDR flag).
    in_flight: Option<bool>,
    pub caps_text: String,
}

/// The codec-specific parts of a video profile; [`Prof::info`] chains them.
struct Prof<'a> {
    codec: Codec,
    h264: vk::VideoEncodeH264ProfileInfoKHR<'a>,
    h265: vk::VideoEncodeH265ProfileInfoKHR<'a>,
    usage: vk::VideoEncodeUsageInfoKHR<'a>,
}

impl<'a> Prof<'a> {
    fn new(codec: Codec) -> Prof<'a> {
        Prof {
            codec,
            h264: vk::VideoEncodeH264ProfileInfoKHR::default().std_profile_idc(StdVideoH264ProfileIdc_STD_VIDEO_H264_PROFILE_IDC_HIGH),
            h265: vk::VideoEncodeH265ProfileInfoKHR::default().std_profile_idc(StdVideoH265ProfileIdc_STD_VIDEO_H265_PROFILE_IDC_MAIN),
            usage: vk::VideoEncodeUsageInfoKHR::default()
                .video_usage_hints(vk::VideoEncodeUsageFlagsKHR::RECORDING)
                .video_content_hints(vk::VideoEncodeContentFlagsKHR::DESKTOP)
                .tuning_mode(vk::VideoEncodeTuningModeKHR::HIGH_QUALITY),
        }
    }

    fn info(&'a mut self) -> vk::VideoProfileInfoKHR<'a> {
        let p = vk::VideoProfileInfoKHR::default()
            .video_codec_operation(self.codec.op())
            .chroma_subsampling(vk::VideoChromaSubsamplingFlagsKHR::TYPE_420)
            .luma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
            .chroma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8);
        match self.codec {
            Codec::H264 => p.push_next(&mut self.h264).push_next(&mut self.usage),
            Codec::H265 => p.push_next(&mut self.h265).push_next(&mut self.usage),
        }
    }
}

/// Codec capabilities the parameter sets depend on.
struct CodecCaps {
    min_qp: i32,
    max_qp: i32,
    level: u32,
    syntax: u32,
    /// H.265: CTB and transform block sizes offered.
    ctb: vk::VideoEncodeH265CtbSizeFlagsKHR,
    tb: vk::VideoEncodeH265TransformBlockSizeFlagsKHR,
}

impl Encoder {
    /// Sets up a session for `w`×`h` (even) frames at constant `qp` and returns it with the
    /// NV12 input target.
    pub fn new(gpu: &Gpu, codec: Codec, w: u32, h: u32, qp: i32) -> Result<(Encoder, Nv12), String> {
        let (aw, ah) = (w.next_multiple_of(16), h.next_multiple_of(16));
        let mut prof = Prof::new(codec);
        let profiles = [prof.info()];
        let d = &gpu.device;
        unsafe {
            // Capabilities.
            let mut h264caps = vk::VideoEncodeH264CapabilitiesKHR::default();
            let mut h265caps = vk::VideoEncodeH265CapabilitiesKHR::default();
            let mut enccaps = vk::VideoEncodeCapabilitiesKHR::default();
            let mut caps = vk::VideoCapabilitiesKHR::default().push_next(&mut enccaps);
            caps = match codec {
                Codec::H264 => caps.push_next(&mut h264caps),
                Codec::H265 => caps.push_next(&mut h265caps),
            };
            (gpu.vq_inst.fp().get_physical_device_video_capabilities_khr)(gpu.pdev, &profiles[0], &mut caps)
                .result()
                .map_err(|e| format!("video capabilities ({}): {e}", codec.name()))?;
            let (min_ext, max_ext, gran, max_dpb, max_refs, std_header) = (
                caps.min_coded_extent,
                caps.max_coded_extent,
                caps.picture_access_granularity,
                caps.max_dpb_slots,
                caps.max_active_reference_pictures,
                caps.std_header_version,
            );
            let cc = match codec {
                Codec::H264 => CodecCaps {
                    min_qp: h264caps.min_qp,
                    max_qp: h264caps.max_qp,
                    level: h264caps.max_level_idc as u32,
                    syntax: h264caps.std_syntax_flags.as_raw(),
                    ctb: Default::default(),
                    tb: Default::default(),
                },
                Codec::H265 => CodecCaps {
                    min_qp: h265caps.min_qp,
                    max_qp: h265caps.max_qp,
                    level: h265caps.max_level_idc as u32,
                    syntax: h265caps.std_syntax_flags.as_raw(),
                    ctb: h265caps.ctb_sizes,
                    tb: h265caps.transform_block_sizes,
                },
            };
            let (level, syntax) = (cc.level, cc.syntax);
            let cflags = match codec {
                Codec::H264 => h264caps.flags.as_raw(),
                Codec::H265 => h265caps.flags.as_raw(),
            };
            let caps_text = format!(
                "{} min {}x{} max {}x{} gran {}x{} dpb {} refs {} rc {:#x} quality levels {} level max {} qp {}..{} syntax {:#x} flags {:#x}{}",
                codec.name(),
                min_ext.width,
                min_ext.height,
                max_ext.width,
                max_ext.height,
                gran.width,
                gran.height,
                max_dpb,
                max_refs,
                enccaps.rate_control_modes.as_raw(),
                enccaps.max_quality_levels,
                level,
                cc.min_qp,
                cc.max_qp,
                syntax,
                cflags,
                if codec == Codec::H265 {
                    format!(" ctb {:#x} tb {:#x}", h265caps.ctb_sizes.as_raw(), h265caps.transform_block_sizes.as_raw())
                } else {
                    String::new()
                },
            );
            if aw > max_ext.width || ah > max_ext.height {
                return Err(format!(
                    "{w}x{h} exceeds the encoder's maximum {}x{}",
                    max_ext.width, max_ext.height
                ));
            }
            if max_dpb < 2 || max_refs < 1 {
                return Err("encoder offers too few reference pictures".into());
            }
            let qp = qp.clamp(cc.min_qp, cc.max_qp);
            let rc_disabled = enccaps.rate_control_modes.contains(vk::VideoEncodeRateControlModeFlagsKHR::DISABLED);
            let rc_mode = if rc_disabled {
                vk::VideoEncodeRateControlModeFlagsKHR::DISABLED
            } else {
                vk::VideoEncodeRateControlModeFlagsKHR::DEFAULT
            };

            // NV12 input (also checks the format is offered for encode input).
            let mut plist = vk::VideoProfileListInfoKHR::default().profiles(&profiles);
            let fmt_ok = |usage: vk::ImageUsageFlags| -> Result<bool, String> {
                let mut plist = vk::VideoProfileListInfoKHR::default().profiles(&profiles);
                let info = vk::PhysicalDeviceVideoFormatInfoKHR::default().image_usage(usage).push_next(&mut plist);
                let mut n = 0u32;
                let f = gpu.vq_inst.fp().get_physical_device_video_format_properties_khr;
                f(gpu.pdev, &info, &mut n, std::ptr::null_mut()).result().map_err(vkerr)?;
                let mut props = vec![vk::VideoFormatPropertiesKHR::default(); n as usize];
                f(gpu.pdev, &info, &mut n, props.as_mut_ptr()).result().map_err(vkerr)?;
                Ok(props.iter().any(|p| p.format == NV12))
            };
            if !fmt_ok(vk::ImageUsageFlags::VIDEO_ENCODE_SRC_KHR)? || !fmt_ok(vk::ImageUsageFlags::VIDEO_ENCODE_DPB_KHR)? {
                return Err("encoder doesn't take NV12".into());
            }
            let nv12 = gpu.nv12(aw, ah, &mut plist)?;

            // Session.
            let info = vk::VideoSessionCreateInfoKHR::default()
                .queue_family_index(gpu.enc_qfam)
                .video_profile(&profiles[0])
                .picture_format(NV12)
                .max_coded_extent(vk::Extent2D { width: aw, height: ah })
                .reference_picture_format(NV12)
                .max_dpb_slots(2)
                .max_active_reference_pictures(1)
                .std_header_version(&std_header);
            let mut session = vk::VideoSessionKHR::null();
            (gpu.vq.fp().create_video_session_khr)(d.handle(), &info, std::ptr::null(), &mut session)
                .result()
                .map_err(|e| format!("video session: {e}"))?;
            let mut n = 0u32;
            let f = gpu.vq.fp().get_video_session_memory_requirements_khr;
            f(d.handle(), session, &mut n, std::ptr::null_mut()).result().map_err(vkerr)?;
            let mut reqs = vec![vk::VideoSessionMemoryRequirementsKHR::default(); n as usize];
            f(d.handle(), session, &mut n, reqs.as_mut_ptr()).result().map_err(vkerr)?;
            let mut session_mem = Vec::new();
            let mut binds = Vec::new();
            for r in &reqs {
                let mem = gpu.alloc(r.memory_requirements, vk::MemoryPropertyFlags::empty(), vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
                session_mem.push(mem);
                binds.push(
                    vk::BindVideoSessionMemoryInfoKHR::default()
                        .memory_bind_index(r.memory_bind_index)
                        .memory(mem)
                        .memory_offset(0)
                        .memory_size(r.memory_requirements.size),
                );
            }
            (gpu.vq.fp().bind_video_session_memory_khr)(d.handle(), session, binds.len() as u32, binds.as_ptr())
                .result()
                .map_err(vkerr)?;

            // Parameters: (VPS +) SPS + PPS, read back as Annex B.
            let params = match codec {
                Codec::H264 => h264_params(gpu, session, &cc, w, h, aw, ah)?,
                Codec::H265 => h265_params(gpu, session, &cc, w, h, aw, ah)?,
            };
            let get_hdr = || -> Result<Vec<u8>, String> {
                let mut get_h264 = vk::VideoEncodeH264SessionParametersGetInfoKHR::default().write_std_sps(true).write_std_pps(true);
                let mut get_h265 =
                    vk::VideoEncodeH265SessionParametersGetInfoKHR::default().write_std_vps(true).write_std_sps(true).write_std_pps(true);
                let mut get = vk::VideoEncodeSessionParametersGetInfoKHR::default().video_session_parameters(params);
                get = match codec {
                    Codec::H264 => get.push_next(&mut get_h264),
                    Codec::H265 => get.push_next(&mut get_h265),
                };
                let mut fb_h264 = vk::VideoEncodeH264SessionParametersFeedbackInfoKHR::default();
                let mut fb_h265 = vk::VideoEncodeH265SessionParametersFeedbackInfoKHR::default();
                let mut fb = vk::VideoEncodeSessionParametersFeedbackInfoKHR::default();
                fb = match codec {
                    Codec::H264 => fb.push_next(&mut fb_h264),
                    Codec::H265 => fb.push_next(&mut fb_h265),
                };
                let f = gpu.venc.fp().get_encoded_video_session_parameters_khr;
                let mut size = 0usize;
                f(d.handle(), &get, &mut fb, &mut size, std::ptr::null_mut()).result().map_err(vkerr)?;
                let mut hdr = vec![0u8; size];
                f(d.handle(), &get, &mut fb, &mut size, hdr.as_mut_ptr() as *mut _).result().map_err(vkerr)?;
                hdr.truncate(size);
                Ok(hdr)
            };
            let hdr = get_hdr()?;
            let find = |t: u8| split_annexb(&hdr).find(|n| nal_type(codec, n) == Some(t)).map(<[u8]>::to_vec);
            let headers = match codec {
                Codec::H264 => match (find(7), find(8)) {
                    (Some(sps), Some(pps)) => Headers::Avc { sps, pps },
                    _ => return Err("driver returned no SPS/PPS".into()),
                },
                Codec::H265 => match (find(32), find(33), find(34)) {
                    (Some(vps), Some(sps), Some(pps)) => Headers::Hevc { vps, sps, pps },
                    _ => return Err("driver returned no VPS/SPS/PPS".into()),
                },
            };

            // DPB: one image, two layers.
            let mut plist = vk::VideoProfileListInfoKHR::default().profiles(&profiles);
            let dinfo = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(NV12)
                .extent(vk::Extent3D { width: aw, height: ah, depth: 1 })
                .mip_levels(1)
                .array_layers(2)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::VIDEO_ENCODE_DPB_KHR)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .push_next(&mut plist);
            let dpb = d.create_image(&dinfo, None).map_err(vkerr)?;
            let dpb_mem = gpu.alloc(d.get_image_memory_requirements(dpb), vk::MemoryPropertyFlags::DEVICE_LOCAL, vk::MemoryPropertyFlags::empty())?;
            d.bind_image_memory(dpb, dpb_mem, 0).map_err(vkerr)?;
            let mut views = [vk::ImageView::null(); 2];
            for (i, v) in views.iter_mut().enumerate() {
                *v = d
                    .create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(dpb)
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(NV12)
                            .subresource_range(
                                vk::ImageSubresourceRange::default()
                                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                                    .level_count(1)
                                    .base_array_layer(i as u32)
                                    .layer_count(1),
                            ),
                        None,
                    )
                    .map_err(vkerr)?;
            }

            // Bitstream buffer (host-readable).
            let mut plist = vk::VideoProfileListInfoKHR::default().profiles(&profiles);
            let bits = d
                .create_buffer(
                    &vk::BufferCreateInfo::default()
                        .size(BITSTREAM)
                        .usage(vk::BufferUsageFlags::VIDEO_ENCODE_DST_KHR)
                        .push_next(&mut plist),
                    None,
                )
                .map_err(vkerr)?;
            let req = d.get_buffer_memory_requirements(bits);
            let t = gpu
                .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::HOST_VISIBLE, vk::MemoryPropertyFlags::HOST_CACHED)
                .ok_or("no host-visible memory for the bitstream")?;
            let bits_coherent =
                gpu.mem_props.memory_types[t as usize].property_flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT);
            let bits_mem = d
                .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(t), None)
                .map_err(vkerr)?;
            d.bind_buffer_memory(bits, bits_mem, 0).map_err(vkerr)?;
            let bits_ptr = d.map_memory(bits_mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(vkerr)? as *const u8;

            // Feedback query.
            let mut qprof = Prof::new(codec);
            let mut qprofile = qprof.info();
            let mut qfb = vk::QueryPoolVideoEncodeFeedbackCreateInfoKHR::default().encode_feedback_flags(
                vk::VideoEncodeFeedbackFlagsKHR::BITSTREAM_BUFFER_OFFSET | vk::VideoEncodeFeedbackFlagsKHR::BITSTREAM_BYTES_WRITTEN,
            );
            let query = d
                .create_query_pool(
                    &vk::QueryPoolCreateInfo::default()
                        .query_type(vk::QueryType::VIDEO_ENCODE_FEEDBACK_KHR)
                        .query_count(1)
                        .push_next(&mut qfb)
                        .push_next(&mut qprofile),
                    None,
                )
                .map_err(vkerr)?;

            let cmd = d
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default().command_pool(gpu.enc_pool).command_buffer_count(1),
                )
                .map_err(vkerr)?[0];
            let mut st =
                vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE).initial_value(0);
            let timeline = d.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut st), None).map_err(vkerr)?;

            let enc = Encoder {
                aw,
                ah,
                session,
                params,
                session_mem,
                dpb,
                dpb_mem,
                dpb_views: views,
                bits,
                bits_mem,
                bits_ptr,
                bits_coherent,
                query,
                cmd,
                timeline,
                value: 0,
                codec,
                headers,
                qp,
                rc_disabled,
                rc_mode,
                started: false,
                frame_num: 0,
                poc: 0,
                idr_id: 0,
                slot: 0,
                has_ref: false,
                in_flight: None,
                caps_text,
            };
            Ok((enc, nv12))
        }
    }

    /// Submits the encoding of the NV12 input once the timeline reaches `self.value`
    /// (signalled by the conversion); [`Encoder::collect`] returns the bitstream.
    pub fn submit(&mut self, gpu: &Gpu, input: &Nv12, idr: bool) -> Result<(), String> {
        let idr = idr || !self.has_ref;
        let d = &gpu.device;
        let ext = vk::Extent2D { width: self.aw, height: self.ah };
        let cur = self.slot;
        let prev = 1 - cur;
        unsafe {
            let cmd = self.cmd;
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty()).map_err(vkerr)?;
            d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
                .map_err(vkerr)?;
            if !self.started {
                let b = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::NONE)
                    .dst_stage_mask(vk::PipelineStageFlags2::VIDEO_ENCODE_KHR)
                    .dst_access_mask(vk::AccessFlags2::VIDEO_ENCODE_READ_KHR | vk::AccessFlags2::VIDEO_ENCODE_WRITE_KHR)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::VIDEO_ENCODE_DPB_KHR)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(self.dpb)
                    .subresource_range(
                        vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(2),
                    )];
                d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&b));
            }
            d.cmd_reset_query_pool(cmd, self.query, 0, 1);

            let res = |layer: u32| {
                vk::VideoPictureResourceInfoKHR::default()
                    .coded_extent(ext)
                    .base_array_layer(0)
                    .image_view_binding(self.dpb_views[layer as usize])
            };
            let res_cur = res(cur);
            let res_prev = res(prev);
            let frame_num = if idr { 0 } else { self.frame_num };
            let poc = if idr { 0 } else { self.poc };
            // H.264 reference info.
            let mut ref_info: StdVideoEncodeH264ReferenceInfo = std::mem::zeroed();
            ref_info.primary_pic_type = if idr {
                StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_IDR
            } else {
                StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_P
            };
            ref_info.FrameNum = frame_num;
            ref_info.PicOrderCnt = (frame_num * 2) as i32;
            let mut prev_info: StdVideoEncodeH264ReferenceInfo = std::mem::zeroed();
            let prev_num = frame_num.wrapping_sub(1) & 0xffff;
            prev_info.primary_pic_type = StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_P;
            prev_info.FrameNum = prev_num;
            prev_info.PicOrderCnt = (prev_num * 2) as i32;
            // H.265 reference info.
            let pic_type5 = if idr {
                StdVideoH265PictureType_STD_VIDEO_H265_PICTURE_TYPE_IDR
            } else {
                StdVideoH265PictureType_STD_VIDEO_H265_PICTURE_TYPE_P
            };
            let mut ref5: StdVideoEncodeH265ReferenceInfo = std::mem::zeroed();
            ref5.pic_type = pic_type5;
            ref5.PicOrderCntVal = poc;
            let mut prev5: StdVideoEncodeH265ReferenceInfo = std::mem::zeroed();
            prev5.pic_type = if poc == 1 {
                StdVideoH265PictureType_STD_VIDEO_H265_PICTURE_TYPE_IDR
            } else {
                StdVideoH265PictureType_STD_VIDEO_H265_PICTURE_TYPE_P
            };
            prev5.PicOrderCntVal = poc - 1;
            let mut dpb_cur = vk::VideoEncodeH264DpbSlotInfoKHR::default().std_reference_info(&ref_info);
            let mut dpb_prev = vk::VideoEncodeH264DpbSlotInfoKHR::default().std_reference_info(&prev_info);
            let mut dpb_cur5 = vk::VideoEncodeH265DpbSlotInfoKHR::default().std_reference_info(&ref5);
            let mut dpb_prev5 = vk::VideoEncodeH265DpbSlotInfoKHR::default().std_reference_info(&prev5);
            let mut setup = vk::VideoReferenceSlotInfoKHR::default().slot_index(cur as i32).picture_resource(&res_cur);
            let mut reference = vk::VideoReferenceSlotInfoKHR::default().slot_index(prev as i32).picture_resource(&res_prev);
            match self.codec {
                Codec::H264 => {
                    setup = setup.push_next(&mut dpb_cur);
                    reference = reference.push_next(&mut dpb_prev);
                }
                Codec::H265 => {
                    setup = setup.push_next(&mut dpb_cur5);
                    reference = reference.push_next(&mut dpb_prev5);
                }
            }

            // Begin: the setup slot is not active yet (-1), the reference is.
            let begin_setup = vk::VideoReferenceSlotInfoKHR::default().slot_index(-1).picture_resource(&res_cur);
            let begin_ref = vk::VideoReferenceSlotInfoKHR::default().slot_index(prev as i32).picture_resource(&res_prev);
            let begin_slots: Vec<vk::VideoReferenceSlotInfoKHR> =
                if idr { vec![begin_setup] } else { vec![begin_setup, begin_ref] };
            let mut rc = vk::VideoEncodeRateControlInfoKHR::default().rate_control_mode(self.rc_mode);
            let mut begin = vk::VideoBeginCodingInfoKHR::default()
                .video_session(self.session)
                .video_session_parameters(self.params)
                .reference_slots(&begin_slots);
            if self.started {
                begin = begin.push_next(&mut rc);
            }
            (gpu.vq.fp().cmd_begin_video_coding_khr)(cmd, &begin);
            if !self.started {
                let mut rc = vk::VideoEncodeRateControlInfoKHR::default().rate_control_mode(self.rc_mode);
                let mut ql = vk::VideoEncodeQualityLevelInfoKHR::default().quality_level(0);
                let ctl = vk::VideoCodingControlInfoKHR::default()
                    .flags(
                        vk::VideoCodingControlFlagsKHR::RESET
                            | vk::VideoCodingControlFlagsKHR::ENCODE_RATE_CONTROL
                            | vk::VideoCodingControlFlagsKHR::ENCODE_QUALITY_LEVEL,
                    )
                    .push_next(&mut rc)
                    .push_next(&mut ql);
                (gpu.vq.fp().cmd_control_video_coding_khr)(cmd, &ctl);
            }

            // H.264 picture.
            let mut lists: StdVideoEncodeH264ReferenceListsInfo = std::mem::zeroed();
            lists.RefPicList0 = [0xffu8; 32];
            lists.RefPicList1 = [0xffu8; 32];
            if !idr {
                lists.RefPicList0[0] = prev as u8;
            }
            let mut pflags: StdVideoEncodeH264PictureInfoFlags = std::mem::zeroed();
            pflags.set_IdrPicFlag(idr as u32);
            pflags.set_is_reference(1);
            let mut pic: StdVideoEncodeH264PictureInfo = std::mem::zeroed();
            pic.flags = pflags;
            pic.idr_pic_id = self.idr_id;
            pic.primary_pic_type = ref_info.primary_pic_type;
            pic.frame_num = frame_num;
            pic.PicOrderCnt = ref_info.PicOrderCnt;
            pic.pRefLists = &lists;
            let mut sh: StdVideoEncodeH264SliceHeader = std::mem::zeroed();
            sh.slice_type = if idr {
                StdVideoH264SliceType_STD_VIDEO_H264_SLICE_TYPE_I
            } else {
                StdVideoH264SliceType_STD_VIDEO_H264_SLICE_TYPE_P
            };
            let qp = if self.rc_disabled { self.qp } else { 0 };
            let slices = [vk::VideoEncodeH264NaluSliceInfoKHR::default().constant_qp(qp).std_slice_header(&sh)];
            let mut h264pic = vk::VideoEncodeH264PictureInfoKHR::default().nalu_slice_entries(&slices).std_picture_info(&pic);
            // H.265 picture: the previous picture as the only reference, in the slice's own RPS.
            let mut lists5: StdVideoEncodeH265ReferenceListsInfo = std::mem::zeroed();
            lists5.RefPicList0 = [0xffu8; 15];
            lists5.RefPicList1 = [0xffu8; 15];
            if !idr {
                lists5.RefPicList0[0] = prev as u8;
            }
            let mut rps: StdVideoH265ShortTermRefPicSet = std::mem::zeroed();
            if !idr {
                rps.num_negative_pics = 1;
                rps.delta_poc_s0_minus1[0] = 0;
                rps.used_by_curr_pic_s0_flag = 1;
            }
            let mut pflags5: StdVideoEncodeH265PictureInfoFlags = std::mem::zeroed();
            pflags5.set_is_reference(1);
            pflags5.set_IrapPicFlag(idr as u32);
            pflags5.set_pic_output_flag(1);
            let mut pic5: StdVideoEncodeH265PictureInfo = std::mem::zeroed();
            pic5.flags = pflags5;
            pic5.pic_type = pic_type5;
            pic5.PicOrderCntVal = poc;
            pic5.pRefLists = &lists5;
            pic5.pShortTermRefPicSet = &rps;
            let mut sh5flags: StdVideoEncodeH265SliceSegmentHeaderFlags = std::mem::zeroed();
            sh5flags.set_first_slice_segment_in_pic_flag(1);
            sh5flags.set_slice_loop_filter_across_slices_enabled_flag(1);
            let mut sh5: StdVideoEncodeH265SliceSegmentHeader = std::mem::zeroed();
            sh5.flags = sh5flags;
            sh5.slice_type = if idr {
                StdVideoH265SliceType_STD_VIDEO_H265_SLICE_TYPE_I
            } else {
                StdVideoH265SliceType_STD_VIDEO_H265_SLICE_TYPE_P
            };
            sh5.MaxNumMergeCand = 5;
            let slices5 = [vk::VideoEncodeH265NaluSliceSegmentInfoKHR::default().constant_qp(qp).std_slice_segment_header(&sh5)];
            let mut h265pic =
                vk::VideoEncodeH265PictureInfoKHR::default().nalu_slice_segment_entries(&slices5).std_picture_info(&pic5);
            let src = vk::VideoPictureResourceInfoKHR::default().coded_extent(ext).image_view_binding(input.view);
            let refs = [reference];
            let mut info = vk::VideoEncodeInfoKHR::default()
                .dst_buffer(self.bits)
                .dst_buffer_offset(0)
                .dst_buffer_range(BITSTREAM)
                .src_picture_resource(src)
                .setup_reference_slot(&setup);
            info = match self.codec {
                Codec::H264 => info.push_next(&mut h264pic),
                Codec::H265 => info.push_next(&mut h265pic),
            };
            if !idr {
                info = info.reference_slots(&refs);
            }
            d.cmd_begin_query(cmd, self.query, 0, vk::QueryControlFlags::empty());
            (gpu.venc.fp().cmd_encode_video_khr)(cmd, &info);
            d.cmd_end_query(cmd, self.query, 0);
            (gpu.vq.fp().cmd_end_video_coding_khr)(cmd, &vk::VideoEndCodingInfoKHR::default());
            d.end_command_buffer(cmd).map_err(vkerr)?;

            let waits = [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.timeline)
                .value(self.value)
                .stage_mask(vk::PipelineStageFlags2::VIDEO_ENCODE_KHR)];
            self.value += 1;
            let signals = [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.timeline)
                .value(self.value)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            let submit = vk::SubmitInfo2::default()
                .wait_semaphore_infos(&waits)
                .command_buffer_infos(&cmds)
                .signal_semaphore_infos(&signals);
            d.queue_submit2(gpu.enc_queue, &[submit], vk::Fence::null()).map_err(vkerr)?;
            self.started = true;
            self.has_ref = true;
            self.slot = prev;
            self.frame_num = (frame_num + 1) & 0xffff;
            self.poc = poc + 1;
            if idr {
                self.idr_id = self.idr_id.wrapping_add(1);
            }
            self.in_flight = Some(idr);
            Ok(())
        }
    }

    /// The bitstream of the submitted frame, once the GPU is done (waits with `block`).
    pub fn collect(&mut self, gpu: &Gpu, block: bool) -> Result<Option<Encoded>, String> {
        let Some(idr) = self.in_flight else { return Ok(None) };
        let d = &gpu.device;
        unsafe {
            let sems = [self.timeline];
            let vals = [self.value];
            if !block && d.get_semaphore_counter_value(self.timeline).map_err(vkerr)? < self.value {
                return Ok(None);
            }
            d.wait_semaphores(&vk::SemaphoreWaitInfo::default().semaphores(&sems).values(&vals), 2_000_000_000)
                .map_err(|e| format!("encode wait: {e}"))?;
            self.in_flight = None;
            let mut out = [[0u32; 3]; 1];
            d.get_query_pool_results(
                self.query,
                0,
                &mut out,
                vk::QueryResultFlags::WAIT | vk::QueryResultFlags::WITH_STATUS_KHR,
            )
            .map_err(vkerr)?;
            let [offset, len, status] = out[0];
            let (offset, len, status) = (offset as usize, len as usize, status as i32);
            if status <= 0 {
                return Err(format!("encode failed (status {status})"));
            }
            if !self.bits_coherent {
                let r = [vk::MappedMemoryRange::default().memory(self.bits_mem).offset(0).size(vk::WHOLE_SIZE)];
                d.invalidate_mapped_memory_ranges(&r).map_err(vkerr)?;
            }
            let data = std::slice::from_raw_parts(self.bits_ptr.add(offset), len);
            let nals = split_annexb(data).map(|n| n.to_vec()).collect();
            Ok(Some(Encoded { nals, idr }))
        }
    }

    pub fn destroy(self, gpu: &Gpu) {
        let d = &gpu.device;
        unsafe {
            let _ = d.device_wait_idle();
            d.destroy_semaphore(self.timeline, None);
            d.free_command_buffers(gpu.enc_pool, &[self.cmd]);
            d.destroy_query_pool(self.query, None);
            d.unmap_memory(self.bits_mem);
            d.destroy_buffer(self.bits, None);
            d.free_memory(self.bits_mem, None);
            for v in self.dpb_views {
                d.destroy_image_view(v, None);
            }
            d.destroy_image(self.dpb, None);
            d.free_memory(self.dpb_mem, None);
            (gpu.vq.fp().destroy_video_session_parameters_khr)(d.handle(), self.params, std::ptr::null());
            (gpu.vq.fp().destroy_video_session_khr)(d.handle(), self.session, std::ptr::null());
            for m in self.session_mem {
                d.free_memory(m, None);
            }
        }
    }
}

/// NAL units of an Annex B stream (start codes stripped).
pub fn split_annexb(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut e = starts.get(k + 1).map(|&n| n - 3).unwrap_or(data.len());
        // A 4-byte start code leaves one zero before the next 00 00 01; trailing zeros too.
        while e > s && data[e - 1] == 0 {
            e -= 1;
        }
        out.push(&data[s..e]);
    }
    out.into_iter()
}

/// NAL unit type of `nal` (first header byte(s)).
pub fn nal_type(codec: Codec, nal: &[u8]) -> Option<u8> {
    let b = *nal.first()?;
    Some(match codec {
        Codec::H264 => b & 0x1f,
        Codec::H265 => (b >> 1) & 0x3f,
    })
}

fn create_params(
    gpu: &Gpu,
    session: vk::VideoSessionKHR,
    codec_info: &mut dyn vk::ExtendsVideoSessionParametersCreateInfoKHR,
) -> Result<vk::VideoSessionParametersKHR, String> {
    let mut quality = vk::VideoEncodeQualityLevelInfoKHR::default().quality_level(0);
    let pinfo = vk::VideoSessionParametersCreateInfoKHR::default().video_session(session).push_next(codec_info).push_next(&mut quality);
    let mut params = vk::VideoSessionParametersKHR::null();
    // SAFETY: valid create info; the handle is owned by the encoder.
    unsafe {
        (gpu.vq.fp().create_video_session_parameters_khr)(gpu.device.handle(), &pinfo, std::ptr::null(), &mut params)
            .result()
            .map_err(|e| format!("session parameters: {e}"))?;
    }
    Ok(params)
}

/// H.264 SPS + PPS: High profile, POC type 2, BT.709 limited range.
fn h264_params(
    gpu: &Gpu,
    session: vk::VideoSessionKHR,
    cc: &CodecCaps,
    w: u32,
    h: u32,
    aw: u32,
    ah: u32,
) -> Result<vk::VideoSessionParametersKHR, String> {
    // SAFETY: plain-data std structs, zero is a valid start for each.
    unsafe {
        let mut vui_flags: StdVideoH264SpsVuiFlags = std::mem::zeroed();
        vui_flags.set_video_signal_type_present_flag(1);
        vui_flags.set_color_description_present_flag(1);
        vui_flags.set_video_full_range_flag(0);
        let mut vui: StdVideoH264SequenceParameterSetVui = std::mem::zeroed();
        vui.flags = vui_flags;
        vui.video_format = 5; // unspecified
        vui.colour_primaries = 1; // BT.709
        vui.transfer_characteristics = 1;
        vui.matrix_coefficients = 1;
        let mut sps_flags: StdVideoH264SpsFlags = std::mem::zeroed();
        sps_flags.set_frame_mbs_only_flag(1);
        sps_flags.set_direct_8x8_inference_flag(1);
        sps_flags.set_vui_parameters_present_flag(1);
        let crop = aw != w || ah != h;
        sps_flags.set_frame_cropping_flag(crop as u32);
        let mut sps: StdVideoH264SequenceParameterSet = std::mem::zeroed();
        sps.flags = sps_flags;
        sps.profile_idc = StdVideoH264ProfileIdc_STD_VIDEO_H264_PROFILE_IDC_HIGH;
        sps.level_idc = cc.level.min(StdVideoH264LevelIdc_STD_VIDEO_H264_LEVEL_IDC_5_2);
        sps.chroma_format_idc = StdVideoH264ChromaFormatIdc_STD_VIDEO_H264_CHROMA_FORMAT_IDC_420;
        sps.log2_max_frame_num_minus4 = 12;
        sps.pic_order_cnt_type = StdVideoH264PocType_STD_VIDEO_H264_POC_TYPE_2;
        sps.max_num_ref_frames = 1;
        sps.pic_width_in_mbs_minus1 = aw / 16 - 1;
        sps.pic_height_in_map_units_minus1 = ah / 16 - 1;
        sps.frame_crop_right_offset = (aw - w) / 2;
        sps.frame_crop_bottom_offset = (ah - h) / 2;
        sps.pSequenceParameterSetVui = &vui;
        let syntax = vk::VideoEncodeH264StdFlagsKHR::from_raw(cc.syntax);
        let mut pps_flags: StdVideoH264PpsFlags = std::mem::zeroed();
        pps_flags.set_transform_8x8_mode_flag(syntax.contains(vk::VideoEncodeH264StdFlagsKHR::TRANSFORM_8X8_MODE_FLAG_SET) as u32);
        pps_flags
            .set_entropy_coding_mode_flag(syntax.contains(vk::VideoEncodeH264StdFlagsKHR::ENTROPY_CODING_MODE_FLAG_SET) as u32);
        pps_flags.set_deblocking_filter_control_present_flag(1);
        let mut pps: StdVideoH264PictureParameterSet = std::mem::zeroed();
        pps.flags = pps_flags;
        let spss = [sps];
        let ppss = [pps];
        let add = vk::VideoEncodeH264SessionParametersAddInfoKHR::default().std_sp_ss(&spss).std_pp_ss(&ppss);
        let mut info =
            vk::VideoEncodeH264SessionParametersCreateInfoKHR::default().max_std_sps_count(1).max_std_pps_count(1).parameters_add_info(&add);
        create_params(gpu, session, &mut info)
    }
}

/// H.265 VPS + SPS + PPS: Main profile, largest CTB offered, no SAO / temporal MVP (one
/// reference, P only), BT.709 limited range.
fn h265_params(
    gpu: &Gpu,
    session: vk::VideoSessionKHR,
    cc: &CodecCaps,
    w: u32,
    h: u32,
    aw: u32,
    ah: u32,
) -> Result<vk::VideoSessionParametersKHR, String> {
    use vk::VideoEncodeH265CtbSizeFlagsKHR as Ctb;
    use vk::VideoEncodeH265TransformBlockSizeFlagsKHR as Tb;
    let log2_ctb = if cc.ctb.contains(Ctb::TYPE_64) {
        6
    } else if cc.ctb.contains(Ctb::TYPE_32) {
        5
    } else if cc.ctb.contains(Ctb::TYPE_16) {
        4
    } else {
        return Err("H.265 encoder offers no CTB size".into());
    };
    let log2_tb_max = if cc.tb.contains(Tb::TYPE_32) {
        5
    } else if cc.tb.contains(Tb::TYPE_16) {
        4
    } else {
        3
    };
    let log2_tb_min = if cc.tb.contains(Tb::TYPE_4) { 2 } else { 3 };
    // SAFETY: plain-data std structs, zero is a valid start for each.
    unsafe {
        let mut ptl_flags: StdVideoH265ProfileTierLevelFlags = std::mem::zeroed();
        ptl_flags.set_general_progressive_source_flag(1);
        ptl_flags.set_general_frame_only_constraint_flag(1);
        let mut ptl: StdVideoH265ProfileTierLevel = std::mem::zeroed();
        ptl.flags = ptl_flags;
        ptl.general_profile_idc = StdVideoH265ProfileIdc_STD_VIDEO_H265_PROFILE_IDC_MAIN;
        ptl.general_level_idc = cc.level.min(StdVideoH265LevelIdc_STD_VIDEO_H265_LEVEL_IDC_6_2);
        let mut dpbm: StdVideoH265DecPicBufMgr = std::mem::zeroed();
        dpbm.max_dec_pic_buffering_minus1[0] = 1;
        let mut vps_flags: StdVideoH265VpsFlags = std::mem::zeroed();
        vps_flags.set_vps_temporal_id_nesting_flag(1);
        vps_flags.set_vps_sub_layer_ordering_info_present_flag(1);
        let mut vps: StdVideoH265VideoParameterSet = std::mem::zeroed();
        vps.flags = vps_flags;
        vps.pDecPicBufMgr = &dpbm;
        vps.pProfileTierLevel = &ptl;

        let mut vui_flags: StdVideoH265SpsVuiFlags = std::mem::zeroed();
        vui_flags.set_video_signal_type_present_flag(1);
        vui_flags.set_colour_description_present_flag(1);
        let mut vui: StdVideoH265SequenceParameterSetVui = std::mem::zeroed();
        vui.flags = vui_flags;
        vui.video_format = 5;
        vui.colour_primaries = 1;
        vui.transfer_characteristics = 1;
        vui.matrix_coeffs = 1;
        let syntax = vk::VideoEncodeH265StdFlagsKHR::from_raw(cc.syntax);
        let mut sps_flags: StdVideoH265SpsFlags = std::mem::zeroed();
        sps_flags.set_sps_temporal_id_nesting_flag(1);
        sps_flags.set_sps_sub_layer_ordering_info_present_flag(1);
        sps_flags.set_amp_enabled_flag(1);
        sps_flags.set_strong_intra_smoothing_enabled_flag(1);
        sps_flags.set_vui_parameters_present_flag(1);
        let crop = aw != w || ah != h;
        sps_flags.set_conformance_window_flag(crop as u32);
        let mut sps: StdVideoH265SequenceParameterSet = std::mem::zeroed();
        sps.flags = sps_flags;
        sps.chroma_format_idc = StdVideoH265ChromaFormatIdc_STD_VIDEO_H265_CHROMA_FORMAT_IDC_420;
        sps.pic_width_in_luma_samples = aw;
        sps.pic_height_in_luma_samples = ah;
        sps.log2_max_pic_order_cnt_lsb_minus4 = 12;
        sps.log2_min_luma_coding_block_size_minus3 = 0;
        sps.log2_diff_max_min_luma_coding_block_size = log2_ctb - 3;
        sps.log2_min_luma_transform_block_size_minus2 = log2_tb_min - 2;
        sps.log2_diff_max_min_luma_transform_block_size = log2_tb_max - log2_tb_min;
        sps.max_transform_hierarchy_depth_inter = 3;
        sps.max_transform_hierarchy_depth_intra = 3;
        // Conformance window in chroma units (4:2:0).
        sps.conf_win_right_offset = (aw - w) / 2;
        sps.conf_win_bottom_offset = (ah - h) / 2;
        sps.pProfileTierLevel = &ptl;
        sps.pDecPicBufMgr = &dpbm;
        sps.pSequenceParameterSetVui = &vui;
        let mut pps_flags: StdVideoH265PpsFlags = std::mem::zeroed();
        pps_flags.set_transform_skip_enabled_flag(syntax.contains(vk::VideoEncodeH265StdFlagsKHR::TRANSFORM_SKIP_ENABLED_FLAG_SET) as u32);
        pps_flags.set_pps_loop_filter_across_slices_enabled_flag(1);
        pps_flags.set_deblocking_filter_control_present_flag(1);
        let mut pps: StdVideoH265PictureParameterSet = std::mem::zeroed();
        pps.flags = pps_flags;
        let vpss = [vps];
        let spss = [sps];
        let ppss = [pps];
        let add = vk::VideoEncodeH265SessionParametersAddInfoKHR::default().std_vp_ss(&vpss).std_sp_ss(&spss).std_pp_ss(&ppss);
        let mut info = vk::VideoEncodeH265SessionParametersCreateInfoKHR::default()
            .max_std_vps_count(1)
            .max_std_sps_count(1)
            .max_std_pps_count(1)
            .parameters_add_info(&add);
        create_params(gpu, session, &mut info)
    }
}

/// Which encoder a recording uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// Vulkan Video, else ffmpeg VA-API, else ffmpeg libx264.
    Auto,
    Vulkan,
    Vaapi,
    X264,
}

impl Backend {
    pub fn parse(s: &str) -> Option<Backend> {
        match s {
            "auto" => Some(Backend::Auto),
            "vulkan" => Some(Backend::Vulkan),
            "vaapi" => Some(Backend::Vaapi),
            "x264" | "software" => Some(Backend::X264),
            _ => None,
        }
    }
}

/// A Vulkan Video encoder or the ffmpeg fallback, behind one interface: the conversion signals
/// `timeline` = `value`, `submit` takes the frame, `collect` returns frames in order.
pub enum AnyEnc {
    Vk(Encoder),
    Ff(crate::ffenc::FfEnc),
}

impl AnyEnc {
    pub fn codec(&self) -> Codec {
        match self {
            AnyEnc::Vk(e) => e.codec,
            AnyEnc::Ff(e) => e.codec,
        }
    }

    /// Parameter sets; the ffmpeg encoder has them after its first frame.
    pub fn headers(&self) -> Option<&Headers> {
        match self {
            AnyEnc::Vk(e) => Some(&e.headers),
            AnyEnc::Ff(e) => e.headers.as_ref(),
        }
    }

    pub fn timeline(&self) -> vk::Semaphore {
        match self {
            AnyEnc::Vk(e) => e.timeline,
            AnyEnc::Ff(e) => e.timeline,
        }
    }

    pub fn value(&self) -> u64 {
        match self {
            AnyEnc::Vk(e) => e.value,
            AnyEnc::Ff(e) => e.value,
        }
    }

    pub fn set_value(&mut self, v: u64) {
        match self {
            AnyEnc::Vk(e) => e.value = v,
            AnyEnc::Ff(e) => e.value = v,
        }
    }

    /// Short description for logs ("vulkan h264", "ffmpeg vaapi h264").
    pub fn label(&self) -> String {
        match self {
            AnyEnc::Vk(e) => format!("vulkan {}", e.codec.name()),
            AnyEnc::Ff(e) => format!("ffmpeg {} {}", e.kind.name(), e.codec.name()),
        }
    }

    pub fn submit(&mut self, gpu: &Gpu, input: &Nv12, idr: bool) -> Result<(), String> {
        match self {
            AnyEnc::Vk(e) => e.submit(gpu, input, idr),
            AnyEnc::Ff(e) => e.submit(gpu, input, idr),
        }
    }

    /// The next finished frame. Vulkan: the one in flight (waits with `block`, which frees the
    /// input image). ffmpeg: whatever is out; waits only after [`AnyEnc::close`].
    pub fn collect(&mut self, gpu: &Gpu, block: bool) -> Result<Option<Encoded>, String> {
        match self {
            AnyEnc::Vk(e) => e.collect(gpu, block),
            AnyEnc::Ff(e) => e.collect(block),
        }
    }

    /// No more frames will come.
    pub fn close(&mut self) {
        if let AnyEnc::Ff(e) = self {
            e.close();
        }
    }

    pub fn destroy(self, gpu: &Gpu) {
        match self {
            AnyEnc::Vk(e) => e.destroy(gpu),
            AnyEnc::Ff(e) => e.destroy(gpu),
        }
    }
}
