//! A graphics instance that can draw on a screen of another device.
//!
//! On a Raspberry Pi the chip that draws and the one that feeds the screen are
//! two DRM devices. Vulkan presents across them, but reports the first alone,
//! and wgpu refuses a screen whose device it does not find in that report.
//! With a single GPU there is no doubt about who draws, so the report is made
//! to name the device of the screen.

use std::ffi::{CStr, c_void};
use std::sync::OnceLock;

use ash::vk;
use wgpu::hal::{self, Instance as _, vulkan};

struct Correction {
    driver: vk::PFN_vkGetPhysicalDeviceProperties2,
    major: i64,
    minor: i64,
}

static CORRECTION: OnceLock<Correction> = OnceLock::new();

/// An instance on which the screens of `device` can be opened, given the
/// number of its node in `/dev/dri`.
pub fn instance_for(device: libc::dev_t) -> Result<wgpu::Instance, String> {
    let flags = wgpu::InstanceFlags::from_env_or_default();
    let descriptor = hal::InstanceDescriptor {
        name: "vpinball",
        flags,
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
        backend_options: wgpu::BackendOptions::default(),
        telemetry: None,
        display: None,
    };
    // SAFETY: nothing else is asked of the caller than a valid descriptor.
    let driver = unsafe { vulkan::Instance::init(&descriptor) }
        .map_err(|error| format!("Vulkan is needed to draw without a desktop: {error}"))?;
    let shared = driver.shared_instance();
    let raw = shared.raw_instance();
    // SAFETY: the instance is alive.
    let devices = unsafe { raw.enumerate_physical_devices() }.map_err(|error| error.to_string())?;
    if devices.len() != 1 {
        // SAFETY: made above, and handed over whole.
        return Ok(unsafe { wgpu::Instance::from_hal::<hal::api::Vulkan>(driver) });
    }
    CORRECTION.get_or_init(|| Correction {
        driver: raw.fp_v1_1().get_physical_device_properties2,
        major: libc::major(device).into(),
        minor: libc::minor(device).into(),
    });
    let entry = shared.entry().clone();
    // SAFETY: the same loader and instance, with one function replaced by
    // another of the same type.
    let corrected = unsafe {
        ash::Instance::load_with(
            |name: &CStr| {
                if name == c"vkGetPhysicalDeviceProperties2" {
                    let replacement: vk::PFN_vkGetPhysicalDeviceProperties2 = device_properties;
                    replacement as *const c_void
                } else {
                    entry
                        .get_instance_proc_addr(raw.handle(), name.as_ptr())
                        .map_or(std::ptr::null(), |function| function as *const c_void)
                }
            },
            raw.handle(),
        )
    };
    let version = shared.instance_api_version();
    let extensions = shared.extensions().to_vec();
    // SAFETY: everything comes from `driver`, which the callback keeps alive
    // for as long as the instance made from it.
    let instance = unsafe {
        vulkan::Instance::from_raw(
            entry.clone(),
            corrected,
            version,
            0,
            None,
            extensions,
            flags,
            wgpu::MemoryBudgetThresholds::default(),
            false,
            Some(Box::new(move || drop(driver))),
        )
        .map_err(|error| error.to_string())?
    };
    // SAFETY: made just above, and handed over whole.
    Ok(unsafe { wgpu::Instance::from_hal::<hal::api::Vulkan>(instance) })
}

/// The driver's answer, with the screen's device in it.
unsafe extern "system" fn device_properties(
    device: vk::PhysicalDevice,
    properties: *mut vk::PhysicalDeviceProperties2<'_>,
) {
    let Some(correction) = CORRECTION.get() else {
        return;
    };
    // SAFETY: the caller's own arguments, then a walk along its chain of
    // structures, each of which starts with its type and the next one.
    unsafe {
        (correction.driver)(device, properties);
        let mut next = (*properties).p_next.cast::<vk::BaseOutStructure<'_>>();
        while !next.is_null() {
            if (*next).s_type == vk::StructureType::PHYSICAL_DEVICE_DRM_PROPERTIES_EXT {
                let drm = &mut *next.cast::<vk::PhysicalDeviceDrmPropertiesEXT<'_>>();
                drm.has_primary = vk::TRUE;
                drm.primary_major = correction.major;
                drm.primary_minor = correction.minor;
            }
            next = (*next).p_next;
        }
    }
}
