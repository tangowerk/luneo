//! H.264 encoding with Vulkan Video (VK_KHR_video_encode_h264).
//!
//! High profile, IDR + P frames only (one reference, two DPB slots in one array image),
//! POC type 2, constant QP (rate control disabled) when the driver offers it. SPS/PPS come back
//! from the driver (`vkGetEncodedVideoSessionParametersKHR`) as Annex B and feed the MP4 `avcC`.

use ash::vk;
use ash::vk::native::*;

use crate::gpu::{Gpu, NV12, Nv12, vkerr};

/// Bitstream buffer per frame (a 3440x1440 IDR at QP 14 stays well below).
const BITSTREAM: u64 = 16 << 20;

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
    /// SPS and PPS NAL units (no start codes).
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
    qp: i32,
    rc_disabled: bool,
    rc_mode: vk::VideoEncodeRateControlModeFlagsKHR,
    started: bool,
    frame_num: u32,
    idr_id: u16,
    slot: u32,
    has_ref: bool,
    /// Submitted frame not collected yet (its IDR flag).
    in_flight: Option<bool>,
    pub caps_text: String,
}

fn profile_chain<'a>(
    h264: &'a mut vk::VideoEncodeH264ProfileInfoKHR<'a>,
    usage: &'a mut vk::VideoEncodeUsageInfoKHR<'a>,
) -> vk::VideoProfileInfoKHR<'a> {
    vk::VideoProfileInfoKHR::default()
        .video_codec_operation(vk::VideoCodecOperationFlagsKHR::ENCODE_H264)
        .chroma_subsampling(vk::VideoChromaSubsamplingFlagsKHR::TYPE_420)
        .luma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
        .chroma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
        .push_next(h264)
        .push_next(usage)
}

impl Encoder {
    /// Sets up a session for `w`×`h` (even) frames at constant `qp` and returns it with the
    /// NV12 input target.
    pub fn new(gpu: &Gpu, w: u32, h: u32, qp: i32) -> Result<(Encoder, Nv12), String> {
        let (aw, ah) = (w.next_multiple_of(16), h.next_multiple_of(16));
        let mut h264p = vk::VideoEncodeH264ProfileInfoKHR::default().std_profile_idc(StdVideoH264ProfileIdc_STD_VIDEO_H264_PROFILE_IDC_HIGH);
        let mut usage = vk::VideoEncodeUsageInfoKHR::default()
            .video_usage_hints(vk::VideoEncodeUsageFlagsKHR::RECORDING)
            .video_content_hints(vk::VideoEncodeContentFlagsKHR::DESKTOP)
            .tuning_mode(vk::VideoEncodeTuningModeKHR::HIGH_QUALITY);
        let profile = profile_chain(&mut h264p, &mut usage);
        let profiles = [profile];
        let d = &gpu.device;
        unsafe {
            // Capabilities.
            let mut h264caps = vk::VideoEncodeH264CapabilitiesKHR::default();
            let mut enccaps = vk::VideoEncodeCapabilitiesKHR::default();
            let mut caps = vk::VideoCapabilitiesKHR::default().push_next(&mut enccaps).push_next(&mut h264caps);
            (gpu.vq_inst.fp().get_physical_device_video_capabilities_khr)(gpu.pdev, &profiles[0], &mut caps)
                .result()
                .map_err(|e| format!("video capabilities: {e}"))?;
            let (min_ext, max_ext, gran, max_dpb, max_refs, std_header) = (
                caps.min_coded_extent,
                caps.max_coded_extent,
                caps.picture_access_granularity,
                caps.max_dpb_slots,
                caps.max_active_reference_pictures,
                caps.std_header_version,
            );
            let caps_text = format!(
                "min {}x{} max {}x{} gran {}x{} dpb {} refs {} rc {:#x} quality levels {} level max {} qp {}..{} syntax {:#x} flags {:#x}",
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
                h264caps.max_level_idc,
                h264caps.min_qp,
                h264caps.max_qp,
                h264caps.std_syntax_flags.as_raw(),
                h264caps.flags.as_raw(),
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
            let qp = qp.clamp(h264caps.min_qp, h264caps.max_qp);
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

            // Parameters: SPS + PPS.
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
            sps.level_idc = h264caps.max_level_idc.min(StdVideoH264LevelIdc_STD_VIDEO_H264_LEVEL_IDC_5_2);
            sps.chroma_format_idc = StdVideoH264ChromaFormatIdc_STD_VIDEO_H264_CHROMA_FORMAT_IDC_420;
            sps.log2_max_frame_num_minus4 = 12;
            sps.pic_order_cnt_type = StdVideoH264PocType_STD_VIDEO_H264_POC_TYPE_2;
            sps.max_num_ref_frames = 1;
            sps.pic_width_in_mbs_minus1 = aw / 16 - 1;
            sps.pic_height_in_map_units_minus1 = ah / 16 - 1;
            sps.frame_crop_right_offset = (aw - w) / 2;
            sps.frame_crop_bottom_offset = (ah - h) / 2;
            sps.pSequenceParameterSetVui = &vui;
            let mut pps_flags: StdVideoH264PpsFlags = std::mem::zeroed();
            pps_flags.set_transform_8x8_mode_flag(
                h264caps.std_syntax_flags.contains(vk::VideoEncodeH264StdFlagsKHR::TRANSFORM_8X8_MODE_FLAG_SET) as u32,
            );
            pps_flags.set_entropy_coding_mode_flag(
                h264caps.std_syntax_flags.contains(vk::VideoEncodeH264StdFlagsKHR::ENTROPY_CODING_MODE_FLAG_SET) as u32,
            );
            pps_flags.set_deblocking_filter_control_present_flag(1);
            let mut pps: StdVideoH264PictureParameterSet = std::mem::zeroed();
            pps.flags = pps_flags;
            let spss = [sps];
            let ppss = [pps];
            let add = vk::VideoEncodeH264SessionParametersAddInfoKHR::default().std_sp_ss(&spss).std_pp_ss(&ppss);
            let mut h264params = vk::VideoEncodeH264SessionParametersCreateInfoKHR::default()
                .max_std_sps_count(1)
                .max_std_pps_count(1)
                .parameters_add_info(&add);
            let mut quality = vk::VideoEncodeQualityLevelInfoKHR::default().quality_level(0);
            let pinfo = vk::VideoSessionParametersCreateInfoKHR::default()
                .video_session(session)
                .push_next(&mut h264params)
                .push_next(&mut quality);
            let mut params = vk::VideoSessionParametersKHR::null();
            (gpu.vq.fp().create_video_session_parameters_khr)(d.handle(), &pinfo, std::ptr::null(), &mut params)
                .result()
                .map_err(|e| format!("session parameters: {e}"))?;
            let mut get_h264 = vk::VideoEncodeH264SessionParametersGetInfoKHR::default().write_std_sps(true).write_std_pps(true);
            let get = vk::VideoEncodeSessionParametersGetInfoKHR::default().video_session_parameters(params).push_next(&mut get_h264);
            let mut fb_h264 = vk::VideoEncodeH264SessionParametersFeedbackInfoKHR::default();
            let mut fb = vk::VideoEncodeSessionParametersFeedbackInfoKHR::default().push_next(&mut fb_h264);
            let f = gpu.venc.fp().get_encoded_video_session_parameters_khr;
            let mut size = 0usize;
            f(d.handle(), &get, &mut fb, &mut size, std::ptr::null_mut()).result().map_err(vkerr)?;
            let mut hdr = vec![0u8; size];
            f(d.handle(), &get, &mut fb, &mut size, hdr.as_mut_ptr() as *mut _).result().map_err(vkerr)?;
            hdr.truncate(size);
            let mut sps_nal = Vec::new();
            let mut pps_nal = Vec::new();
            for nal in split_annexb(&hdr) {
                match nal.first().map(|b| b & 0x1f) {
                    Some(7) => sps_nal = nal.to_vec(),
                    Some(8) => pps_nal = nal.to_vec(),
                    _ => {}
                }
            }
            if sps_nal.is_empty() || pps_nal.is_empty() {
                return Err("driver returned no SPS/PPS".into());
            }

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
            let mut h264p2 = vk::VideoEncodeH264ProfileInfoKHR::default().std_profile_idc(StdVideoH264ProfileIdc_STD_VIDEO_H264_PROFILE_IDC_HIGH);
            let mut usage2 = vk::VideoEncodeUsageInfoKHR::default()
                .video_usage_hints(vk::VideoEncodeUsageFlagsKHR::RECORDING)
                .video_content_hints(vk::VideoEncodeContentFlagsKHR::DESKTOP)
                .tuning_mode(vk::VideoEncodeTuningModeKHR::HIGH_QUALITY);
            let mut qprofile = profile_chain(&mut h264p2, &mut usage2);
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
                sps: sps_nal,
                pps: pps_nal,
                qp,
                rc_disabled,
                rc_mode,
                started: false,
                frame_num: 0,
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
            let mut ref_info: StdVideoEncodeH264ReferenceInfo = std::mem::zeroed();
            ref_info.primary_pic_type = if idr {
                StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_IDR
            } else {
                StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_P
            };
            let frame_num = if idr { 0 } else { self.frame_num };
            ref_info.FrameNum = frame_num;
            ref_info.PicOrderCnt = (frame_num * 2) as i32;
            let mut prev_info: StdVideoEncodeH264ReferenceInfo = std::mem::zeroed();
            let prev_num = frame_num.wrapping_sub(1) & 0xffff;
            prev_info.primary_pic_type = StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_P;
            prev_info.FrameNum = prev_num;
            prev_info.PicOrderCnt = (prev_num * 2) as i32;
            let mut dpb_cur = vk::VideoEncodeH264DpbSlotInfoKHR::default().std_reference_info(&ref_info);
            let mut dpb_prev = vk::VideoEncodeH264DpbSlotInfoKHR::default().std_reference_info(&prev_info);
            let setup = vk::VideoReferenceSlotInfoKHR::default().slot_index(cur as i32).picture_resource(&res_cur).push_next(&mut dpb_cur);
            let reference =
                vk::VideoReferenceSlotInfoKHR::default().slot_index(prev as i32).picture_resource(&res_prev).push_next(&mut dpb_prev);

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
            let slices = [vk::VideoEncodeH264NaluSliceInfoKHR::default()
                .constant_qp(if self.rc_disabled { self.qp } else { 0 })
                .std_slice_header(&sh)];
            let mut h264pic = vk::VideoEncodeH264PictureInfoKHR::default().nalu_slice_entries(&slices).std_picture_info(&pic);
            let src = vk::VideoPictureResourceInfoKHR::default().coded_extent(ext).image_view_binding(input.view);
            let refs = [reference];
            let mut info = vk::VideoEncodeInfoKHR::default()
                .dst_buffer(self.bits)
                .dst_buffer_offset(0)
                .dst_buffer_range(BITSTREAM)
                .src_picture_resource(src)
                .setup_reference_slot(&setup)
                .push_next(&mut h264pic);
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

    /// Submit + collect in one (blocking).
    pub fn encode(&mut self, gpu: &Gpu, input: &Nv12, idr: bool) -> Result<Encoded, String> {
        self.submit(gpu, input, idr)?;
        self.collect(gpu, true)?.ok_or_else(|| "nothing encoded".into())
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
