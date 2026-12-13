//! Picks the Vulkan device and the way frames reach the compositor (B-134).
//!
//! Fast path: own dmabufs on the compositor's main device, shared through linux-dmabuf with the
//! modifiers it accepts. Fallback: render on any device that has the core features and copy each
//! frame into a wl_shm buffer (lavapipe, Venus in VMs, compositors without dmabuf). Every
//! requirement is checked before the device is created, so a missing one ends in a readable
//! error instead of a driver crash.
//!
//! Test switches: `LUNEO_RENDER=shm|dmabuf` forces a path (`auto` or unset: dmabuf when possible);
//! `LUNEO_VK_HIDE=name,…` treats Vulkan extensions or features (by their spec name, e.g.
//! `VK_EXT_image_drm_format_modifier`, `bufferDeviceAddress`) as missing; `timelineExport` hides
//! exportable timeline semaphores, `extensionList` makes a device's extension list unreadable (a
//! broken driver).

use std::ffi::CStr;

use ash::{ext, khr, vk};

use crate::gpu::{FORMAT, MAX_TEX};

/// How frames reach the compositor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Present {
    /// Own dmabufs on the compositor's device (zero copy, explicit sync when offered).
    Dmabuf,
    /// Rendered on the device, read back and copied into wl_shm buffers.
    Shm,
}

impl Present {
    pub fn as_str(self) -> &'static str {
        match self {
            Present::Dmabuf => "dmabuf",
            Present::Shm => "shm",
        }
    }
}

/// The chosen render path, for the log, introspection and `luneo doctor`.
#[derive(Clone, Debug)]
pub struct RenderPath {
    pub present: Present,
    /// Vulkan device name (e.g. "AMD Radeon 860M", "llvmpipe (LLVM 21.1.6, 256 bits)").
    pub device: String,
    /// A CPU (software) Vulkan device such as lavapipe.
    pub software: bool,
    /// Why the dmabuf path wasn't taken (None on the dmabuf path).
    pub reason: Option<String>,
}

impl std::fmt::Display for RenderPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} on {}{}", self.present.as_str(), self.device, if self.software { " (software)" } else { "" })?;
        if let Some(r) = &self.reason {
            write!(f, "; no dmabuf: {r}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Auto,
    Shm,
    Dmabuf,
}

pub(crate) fn mode() -> Result<Mode, String> {
    match std::env::var("LUNEO_RENDER").as_deref() {
        Err(_) | Ok("") | Ok("auto") => Ok(Mode::Auto),
        Ok("shm") => Ok(Mode::Shm),
        Ok("dmabuf") => Ok(Mode::Dmabuf),
        Ok(v) => Err(format!("LUNEO_RENDER={v}: use auto, dmabuf or shm")),
    }
}

/// Names from `LUNEO_VK_HIDE` (comma or space separated).
fn hidden() -> Vec<String> {
    std::env::var("LUNEO_VK_HIDE")
        .map(|v| v.split([',', ' ']).filter(|s| !s.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

/// Device extensions of the dmabuf path.
pub(crate) const DMABUF_EXTS: [&CStr; 5] = [
    khr::external_memory_fd::NAME,
    ext::external_memory_dma_buf::NAME,
    ext::image_drm_format_modifier::NAME,
    khr::external_semaphore_fd::NAME,
    ext::queue_family_foreign::NAME,
];

/// What one physical device offers.
pub(crate) struct Caps {
    pub pdev: vk::PhysicalDevice,
    pub name: String,
    pub software: bool,
    /// It is the compositor's main device (VK_EXT_physical_device_drm matches its dev_t).
    pub main: bool,
    pub qfam: Option<u32>,
    /// Core requirements it lacks (any path).
    pub core_missing: Vec<String>,
    /// Requirements of the dmabuf path it lacks (beyond the core ones).
    pub dmabuf_missing: Vec<String>,
}

fn dev_major_minor(dev: u64) -> (i64, i64) {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    (major as i64, minor as i64)
}

/// Checks `pdev` against luneo's requirements. `main_device`: the compositor's dev_t.
pub(crate) unsafe fn caps(instance: &ash::Instance, pdev: vk::PhysicalDevice, main_device: Option<u64>) -> Caps {
    let hide = hidden();
    let hidden = |n: &str| hide.iter().any(|h| h == n);
    unsafe {
        let props = instance.get_physical_device_properties(pdev);
        let name = props.device_name_as_c_str().map_or_else(|_| "?".to_string(), |n| n.to_string_lossy().into_owned());
        let software = props.device_type == vk::PhysicalDeviceType::CPU;
        // A driver that fails here makes only its own device unusable, not the selection (review b-01).
        let (exts, exts_err) = match instance.enumerate_device_extension_properties(pdev) {
            Ok(_) if hidden("extensionList") => (Vec::new(), Some(vk::Result::ERROR_INITIALIZATION_FAILED)),
            Ok(list) => (list, None),
            Err(r) => (Vec::new(), Some(r)),
        };
        let has = |n: &CStr| {
            exts.iter().any(|x| x.extension_name_as_c_str() == Ok(n)) && !hidden(&n.to_string_lossy())
        };
        let qfam = instance
            .get_physical_device_queue_family_properties(pdev)
            .iter()
            .position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS))
            .map(|i| i as u32);

        let mut core = Vec::new();
        if let Some(r) = exts_err {
            core.push(format!("a readable extension list ({r})"));
        }
        if qfam.is_none() {
            core.push("a graphics queue".to_string());
        }
        if props.api_version < vk::API_VERSION_1_3 {
            core.push(format!(
                "Vulkan 1.3 (offers {}.{})",
                vk::api_version_major(props.api_version),
                vk::api_version_minor(props.api_version)
            ));
        } else {
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default();
            let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f13).push_next(&mut f12);
            instance.get_physical_device_features2(pdev, &mut f2);
            let feats: [(&str, u32); 9] = [
                ("dynamicRendering", f13.dynamic_rendering),
                ("synchronization2", f13.synchronization2),
                ("timelineSemaphore", f12.timeline_semaphore),
                ("bufferDeviceAddress", f12.buffer_device_address),
                ("runtimeDescriptorArray", f12.runtime_descriptor_array),
                ("descriptorBindingPartiallyBound", f12.descriptor_binding_partially_bound),
                ("descriptorBindingSampledImageUpdateAfterBind", f12.descriptor_binding_sampled_image_update_after_bind),
                ("descriptorBindingUpdateUnusedWhilePending", f12.descriptor_binding_update_unused_while_pending),
                ("shaderSampledImageArrayNonUniformIndexing", f12.shader_sampled_image_array_non_uniform_indexing),
            ];
            core.extend(feats.iter().filter(|(n, v)| *v == 0 || hidden(n)).map(|(n, _)| n.to_string()));
            let mut p12 = vk::PhysicalDeviceVulkan12Properties::default();
            let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut p12);
            instance.get_physical_device_properties2(pdev, &mut p2);
            let per_stage = p12.max_per_stage_descriptor_update_after_bind_sampled_images;
            let per_set = p12.max_descriptor_set_update_after_bind_sampled_images;
            if per_stage < MAX_TEX || per_set < MAX_TEX {
                core.push(format!("{MAX_TEX} update-after-bind sampled images (offers {})", per_stage.min(per_set)));
            }
            let fp = instance.get_physical_device_format_properties(pdev, FORMAT);
            let need = vk::FormatFeatureFlags::COLOR_ATTACHMENT
                | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND
                | vk::FormatFeatureFlags::TRANSFER_SRC;
            if !fp.optimal_tiling_features.contains(need) {
                core.push("B8G8R8A8_UNORM colour attachments".to_string());
            }
        }

        let mut dmabuf: Vec<String> =
            DMABUF_EXTS.iter().filter(|n| !has(n)).map(|n| n.to_string_lossy().into_owned()).collect();
        // Each image's timeline goes to the compositor as DRM syncobj: it must be exportable as
        // an opaque fd (Venus crashed in vkQueueSubmit2 signalling one, B-132 B6).
        if dmabuf.is_empty() && props.api_version >= vk::API_VERSION_1_3 {
            let mut ty = vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
            let info = vk::PhysicalDeviceExternalSemaphoreInfo::default()
                .handle_type(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD)
                .push_next(&mut ty);
            let mut out = vk::ExternalSemaphoreProperties::default();
            instance.get_physical_device_external_semaphore_properties(pdev, &info, &mut out);
            if !out.external_semaphore_features.contains(vk::ExternalSemaphoreFeatureFlags::EXPORTABLE)
                || hidden("timelineExport")
            {
                dmabuf.push("exportable timeline semaphores (opaque fd)".to_string());
            }
        }
        let mut main = false;
        if has(ext::physical_device_drm::NAME) {
            if let Some(dev) = main_device {
                let (maj, min) = dev_major_minor(dev);
                let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
                let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut drm);
                instance.get_physical_device_properties2(pdev, &mut p2);
                main = (drm.has_render != 0 && (drm.render_major, drm.render_minor) == (maj, min))
                    || (drm.has_primary != 0 && (drm.primary_major, drm.primary_minor) == (maj, min));
            }
        } else {
            dmabuf.push(ext::physical_device_drm::NAME.to_string_lossy().into_owned());
        }
        Caps { pdev, name, software, main, qfam, core_missing: core, dmabuf_missing: dmabuf }
    }
}

/// The device and path to use.
pub(crate) struct Choice {
    pub index: usize,
    pub path: RenderPath,
    /// Modifiers for the dmabuf path (empty on shm).
    pub modifiers: Vec<u64>,
}

/// Picks among `cands`. `modifiers(i)`: the common modifiers of candidate `i` with the
/// compositor (only asked for the main device).
pub(crate) fn choose(
    cands: &[Caps],
    mode: Mode,
    main_device: Option<u64>,
    mut modifiers: impl FnMut(usize) -> Vec<u64>,
) -> Result<Choice, String> {
    let main = cands.iter().position(|c| c.main);
    let reason = match (mode, main_device, main) {
        (Mode::Shm, ..) => "LUNEO_RENDER=shm".to_string(),
        (_, None, _) => "the compositor offers no linux-dmabuf feedback".to_string(),
        (_, Some(_), None) => {
            if cands.is_empty() {
                "no Vulkan device".to_string()
            } else {
                format!("no Vulkan device is the compositor's GPU (found: {})", names(cands))
            }
        }
        (_, Some(_), Some(i)) => {
            let c = &cands[i];
            if !c.core_missing.is_empty() {
                format!("{} lacks {}", c.name, c.core_missing.join(", "))
            } else if !c.dmabuf_missing.is_empty() {
                format!("{} lacks {}", c.name, c.dmabuf_missing.join(", "))
            } else {
                let mods = modifiers(i);
                if !mods.is_empty() {
                    let path = RenderPath { present: Present::Dmabuf, device: c.name.clone(), software: c.software, reason: None };
                    return Ok(Choice { index: i, path, modifiers: mods });
                }
                format!("{} and the compositor share no exportable ARGB8888 modifier", c.name)
            }
        }
    };
    if mode == Mode::Dmabuf {
        return Err(format!("LUNEO_RENDER=dmabuf, but {reason}"));
    }
    // shm: the compositor's device, else another GPU, else a software device.
    let usable = |c: &&Caps| c.core_missing.is_empty();
    let pick = main
        .filter(|&i| usable(&&cands[i]))
        .or_else(|| cands.iter().position(|c| usable(&c) && !c.software))
        .or_else(|| cands.iter().position(|c| usable(&c)));
    match pick {
        Some(i) => {
            let c = &cands[i];
            let path = RenderPath { present: Present::Shm, device: c.name.clone(), software: c.software, reason: Some(reason) };
            Ok(Choice { index: i, path, modifiers: Vec::new() })
        }
        None if cands.is_empty() => Err("no Vulkan device (install a GPU driver such as vulkan-radeon, vulkan-intel or \
            nvidia-utils, or vulkan-swrast for software rendering)"
            .to_string()),
        None => Err(format!(
            "no usable Vulkan device: {}",
            cands.iter().map(|c| format!("{} lacks {}", c.name, c.core_missing.join(", "))).collect::<Vec<_>>().join("; ")
        )),
    }
}

fn names(cands: &[Caps]) -> String {
    cands.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", ")
}

/// Modifiers `pdev` can render to and export, intersected with the compositor's list.
pub(crate) unsafe fn usable_modifiers(instance: &ash::Instance, pdev: vk::PhysicalDevice, wanted: &[u64]) -> Vec<u64> {
    unsafe {
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut fp = vk::FormatProperties2::default().push_next(&mut list);
        instance.get_physical_device_format_properties2(pdev, FORMAT, &mut fp);
        let mut props = vec![vk::DrmFormatModifierPropertiesEXT::default(); list.drm_format_modifier_count as usize];
        list.p_drm_format_modifier_properties = props.as_mut_ptr();
        let mut fp = vk::FormatProperties2::default().push_next(&mut list);
        instance.get_physical_device_format_properties2(pdev, FORMAT, &mut fp);

        props
            .iter()
            .filter(|p| p.drm_format_modifier_tiling_features.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT))
            .map(|p| p.drm_format_modifier)
            .filter(|m| wanted.contains(m))
            .filter(|&m| {
                let mut mi = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
                    .drm_format_modifier(m)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE);
                let mut ext_info =
                    vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
                let info = vk::PhysicalDeviceImageFormatInfo2::default()
                    .format(FORMAT)
                    .ty(vk::ImageType::TYPE_2D)
                    .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                    .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
                    .push_next(&mut mi)
                    .push_next(&mut ext_info);
                let mut ext_props = vk::ExternalImageFormatProperties::default();
                let mut out = vk::ImageFormatProperties2::default().push_next(&mut ext_props);
                instance.get_physical_device_image_format_properties2(pdev, &info, &mut out).is_ok()
                    && ext_props
                        .external_memory_properties
                        .external_memory_features
                        .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(name: &str, main: bool, software: bool, core: &[&str], dmabuf: &[&str]) -> Caps {
        Caps {
            pdev: vk::PhysicalDevice::null(),
            name: name.into(),
            software,
            main,
            qfam: Some(0),
            core_missing: core.iter().map(|s| s.to_string()).collect(),
            dmabuf_missing: dmabuf.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn gpu_with_everything_takes_dmabuf() {
        let c = [cand("gpu", true, false, &[], &[])];
        let ch = choose(&c, Mode::Auto, Some(1), |_| vec![0]).unwrap();
        assert_eq!(ch.path.present, Present::Dmabuf);
        assert!(ch.path.reason.is_none());
    }

    #[test]
    fn forced_shm_stays_on_the_gpu() {
        let c = [cand("gpu", true, false, &[], &[]), cand("llvmpipe", false, true, &[], &[])];
        let ch = choose(&c, Mode::Shm, Some(1), |_| vec![0]).unwrap();
        assert_eq!((ch.path.present, ch.index), (Present::Shm, 0));
    }

    #[test]
    fn lavapipe_alone_takes_shm() {
        let c = [cand("llvmpipe", false, true, &[], &["VK_EXT_physical_device_drm"])];
        let ch = choose(&c, Mode::Auto, Some(1), |_| vec![]).unwrap();
        assert_eq!(ch.path.present, Present::Shm);
        assert!(ch.path.software);
        assert!(ch.path.reason.unwrap().contains("compositor's GPU"));
    }

    #[test]
    fn missing_dmabuf_extension_falls_back_on_the_same_gpu() {
        let c = [cand("gpu", true, false, &[], &["VK_EXT_image_drm_format_modifier"]), cand("llvmpipe", false, true, &[], &[])];
        let ch = choose(&c, Mode::Auto, Some(1), |_| vec![0]).unwrap();
        assert_eq!((ch.path.present, ch.index), (Present::Shm, 0));
        assert!(ch.path.reason.unwrap().contains("VK_EXT_image_drm_format_modifier"));
    }

    #[test]
    fn no_common_modifier_falls_back() {
        let c = [cand("gpu", true, false, &[], &[])];
        let ch = choose(&c, Mode::Auto, Some(1), |_| vec![]).unwrap();
        assert_eq!(ch.path.present, Present::Shm);
    }

    #[test]
    fn missing_core_feature_is_a_readable_error() {
        let c = [cand("gpu", true, false, &["bufferDeviceAddress"], &[])];
        let e = choose(&c, Mode::Auto, Some(1), |_| vec![0]).err().unwrap();
        assert!(e.contains("gpu lacks bufferDeviceAddress"), "{e}");
    }

    #[test]
    fn forced_dmabuf_without_it_is_an_error() {
        let c = [cand("llvmpipe", false, true, &[], &[])];
        let e = choose(&c, Mode::Dmabuf, None, |_| vec![]).err().unwrap();
        assert!(e.contains("LUNEO_RENDER=dmabuf"), "{e}");
    }

    #[test]
    fn no_device_at_all() {
        let e = choose(&[], Mode::Auto, None, |_| vec![]).err().unwrap();
        assert!(e.contains("no Vulkan device"), "{e}");
    }
}
